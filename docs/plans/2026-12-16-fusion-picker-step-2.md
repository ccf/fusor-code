# Fusions, build step 2: the lead at another destination

**Spec:** `docs/specs/2026-12-15-live-model-pairing.md`, "Build order", step 2. Read sections 3, 5 and 6 in full before building, and "To verify on the first live run". Step 1 is merged; its plans are `docs/plans/2026-12-15-fusion-picker-step-1.md` and `docs/plans/2026-12-16-fusion-picker-step-1c.md`. Where a step 1 plan and the merged code differ, the code wins.

**Base commit:** `93eab4e` on `main`, with pull request 177 counted in. That pull request makes the picker list only the current model of each line; it is about to merge, and 2a starts after it. Every file and line reference below was checked against `93eab4e`, except those to `crates/fusor-tui/src/models.rs` and `crates/fusor-tui/src/models/tests.rs`, which are to that pull request's head, `ff5ac39`. It moves no line in any other file this plan cites.

**What step 2 is.** Until now the lead can change model only inside its own provider. Step 2 lets a person move the lead to any model they have a key and a price for: another provider, or another upstream vendor at OpenRouter. It adds the rule for when such a change takes effect, the view of the history that the new model is sent, the provider client built at the change, and the picker and warning that name the new destination before anything is sent there.

**Step 2 is split in five parts.** An honest count is about 4,500 changed lines, tests included. Each part below is one pull request. Each builds and passes alone, on the merge commit of the part before it. Each has its own file list, tasks, tests, commands and reviewer list.

| Part | What | Code | Tests | Total |
| --- | --- | --- | --- | --- |
| 2a | The three builders' bytes pinned; the destination function | about 90 | about 420 | about 510 |
| 2b | When a change takes effect: the next turn for another destination | about 110 | about 400 | about 510 |
| 2c | The view of the history; each turn's own destination | about 270 | about 840 | about 1,110 |
| 2d | The provider built at the change; the undo of a refused first request; cost across providers | about 290 | about 800 | about 1,090 |
| 2e | Select lead across destinations; the warning's `Sent to` and `When`; the note at a resume | about 365 | about 910 | about 1,275 |

These figures already hold the 40 per cent that the parts of step 1 ran over their first counts. 2e is the largest. If it must be cut, its seam is between Task 11 and Task 12: after Task 11 alone the picker lists every provider, and Enter on a row at another provider is still refused as today. Task 13, the note at a resume, depends on neither half and goes with the second.

**Between the parts.** Every part leaves a session that works and says the truth.

- After 2a nothing a person can see has changed.
- After 2b a typed change of OpenRouter upstream vendor waits for the next turn, and the status line says `next turn`. What is sent is as today.
- After 2c that change no longer sends the old vendor's reasoning to the new one.
- After 2d the session can change provider, but nothing can ask it to: the chat still refuses another provider. A change of OpenRouter vendor whose first request the new vendor refuses as invalid is undone, and the chat says so.
- After 2e everything is on.

Until 2e is merged, a typed change of OpenRouter vendor under 20,000 tokens is still not asked about. That is as today (the 1c plan, "Noted, not fixed"). It is the reason not to cut a release between 2b and 2e (decided, item 8 of "Decided by the lead").

**The first release that holds 2e is gated.** It is not cut until the checks of "To verify on the first live run" have been made against the real providers and have passed. The reason is in that section.

**The rules step 1 set, which every part keeps.**

- The chat keeps no copy of the session's model-change state. The model on screen comes from the session's events, in order (`App::show_model`, `app.rs:702`). A waiting change is read from the session's handle at each use (`Controls::waiting`, `commands.rs:49`). Whether a change goes to another destination is worked out from those two at each draw and each key.
- A cost is never confirmed by a key not pressed for it. Enter and `c` answer the warning only after a second with no key (`models.rs:338` to `342`). Step 2 changes nothing in that rule. The warning for a new destination is under it too.
- Nothing of the picker or the warning is left in the scrollback.

## Spec corrections needed

1. **Stats and replay already read the record.** The spec lists `fusor-code/src/stats.rs` for step 2, and says stats "reads a lead `model_switch` as it reads a resume record". Step 1 built that: `Summary::from_log` (`stats.rs:208` to `213`), the wasted-spend walk (`stats.rs:623` to `631`) and `billed_attempts` (`rebuild.rs:40` to `45`) all move to `to`'s provider at a lead `model_switch`. A test with a hand-written record holds it (`stats.rs:976`). Step 2 changes no code in `stats.rs`. It adds the end-to-end test the spec names, in the file's test module.
2. **No message says where it was produced.** The spec says "the request builder sends a view of the history" and "only turns produced at another destination are affected". But `Message` holds a role and its blocks (`fusor-protocol/src/message.rs:19` to `22`), `ModelRequest` holds messages only (`fusor-provider/src/provider.rs:21` to `33`), and a `ModelTurn` record holds a bare model id. Step 2 adds one field to `ModelRequest`: each message's own destination. The session fills it as replies arrive. A replay works it out from the start, resume and lead `model_switch` records. No new record and no new field in the log is needed: the record that makes replay agree is step 1's `model_switch`.
3. **The code has no id rules.** The spec's table sends a tool-call id unchanged "when it fits the new provider's id rules". No builder checks an id today. This plan sets one rule for the three providers (decision D8).
4. **Launch has no function that builds a provider.** The spec says a provider is "built at the switch by launch's own code path". Launch builds its providers inline (`launch.rs:525` to `536`), after a key check that is also inline (`launch.rs:481` to `487`). 2d moves both into one function that launch and the change both call.
5. **The session has one provider and no way to take another.** `Session.provider` (`session.rs:466`) is set once from `SessionDeps`. The handle's own doc comment says "the session keeps its provider" (`session.rs:396` to `400`). 2d lets a change carry its provider.
6. **The code has no "turn".** The session loop runs request by request (`session.rs:1024`). This plan defines the start of a turn from the history (decision D2).
7. **A test holds the session to the old rule.** `a_model_switch_between_openrouter_upstreams_resolves_the_tier_again` (`crates/fusor-agent/tests/hooks.rs:935`) changes the OpenRouter vendor between two tool rounds and expects the second request on the new vendor. The 1a plan kept that on purpose (its correction 2). 2b changes the test: the change now waits for the next turn.
8. **The picker's vendor rule and the cache's differ.** The chat's own `vendor` takes the text before the first `/` (`models.rs:107` to `109`). The cache code first drops a leading `~`, the mark of a latest alias (`fusor-provider/src/cache.rs:20` to `22`). So `~anthropic/claude-opus-5.5` is the vendor `~anthropic` to the chat and Anthropic's to the cache. 2a makes one function, which drops the `~`.
9. **"A new destination" is not defined.** Section 5 says a new destination changes the `Sent to` row and is never skipped. It does not say new to what. This plan reads it as: any destination other than the one the lead is at now (decision D19; decided, item 4).
10. **The spec's two `Sent to` forms differ for no reason.** It gives `OpenAI as well, from the next turn` and `OpenAI through OpenRouter as well`. This plan ends both with `, from the next turn` (decision D20).
11. **The status line has two forms now.** The spec gives only `(Sonnet 5.5 next turn)`. Step 1 shows `(NAME next request)` (`status.rs:45`). Both stay: `next request` for a change inside the destination, `next turn` for one to another destination.
12. **Step 2's file list is short.** It also needs: `crates/fusor-provider/src/{provider,lib}.rs` and two new files, `destination.rs` and `view.rs`; `crates/fusor-agent/src/{rebuild,live}.rs`; `crates/fusor-code/src/tui_cmd.rs`; `crates/fusor-tui/src/{lib,commands,app,status,resume}.rs`; tests and one fixture in four crates; and `CHANGELOG.md`. `crates/fusor-code/src/headless.rs` is read and not changed.
13. **The spec's golden test already half exists.** `request_bytes_are_unchanged_for_each_provider` (`crates/fusor-provider/tests/cache.rs:174`) pins a history of one tool round with no reasoning. The spec's `request_bytes_are_unchanged_without_a_switch` is new: it pins a history that holds every kind of block.
14. **Two guards see more than the view.** The secret scan reads every block of the history, not the view (`scanning.rs:63`). The size estimate counts every block too (`size.rs:13`). So a secret in a dropped block still stops the request, and the size errs high. Both stay as they are.
15. **Resume still goes back to the first model.** Launch resumes on the model in `meta.json` (`launch.rs:343`), and `check_resume_provider` compares with it (`session.rs:540`). Section 7 changes both in step 4. "Out of scope" says what a resume does until then. 2e adds one chat note, so that the move back is said.
16. **The trial covers one refusal only.** The spec's trial undoes a first request refused for size (`session.rs:1269` to `1280`). Any other refusal ends the run: the loop returns `stopped_by(..)` (`session.rs:1307`) and the chat exits. After a change to another destination that is a new risk: the new provider may refuse, as invalid, a turn another provider produced. 2d makes the trial undo that refusal too (decision D23).
17. **The picker now leaves out a superseded model.** Pull request 177 added the rule for the one group step 1 lists. 2e states it for every group (decision D24).

## What is there today

- **The request.** `ModelRequest` (`provider.rs:21` to `33`) has the bare model id, the system blocks, the messages, the tools and four settings. It is built in two places in the session: the ordinary request (`session.rs:1095` to `1104`) and the summary's (`session.rs:1548` to `1557`). The replay builds a third (`rebuild.rs:89` to `98`). There are 32 literals of it in the workspace, 28 of them in test files.
- **The Anthropic builder** sends the messages as they are: `"messages": req.messages` (`anthropic/request.rs:62`). Thinking, redacted thinking, every `extra` field and every `Raw` block go out as stored.
- **The OpenAI builder** turns each message into input items (`push_items`, `openai/request.rs:88` to `166`). Assistant text and tool calls get their item id back from `extra["openai_item_id"]` (`with_id`, lines 75 to 80; `ITEM_ID_KEY`, line 20). Every `Raw` block is sent as it is (line 162): that is how an encrypted reasoning item is replayed. Thinking and redacted thinking are left out (line 163). The plan wire uses the same function (`build`, lines 192 to 251).
- **The OpenRouter builder** makes one chat message per turn (`push_messages`, `openrouter/request.rs:86` to `144`). A `Raw` block whose type starts with `reasoning.` goes into `reasoning_details` (lines 47 to 51 and 113). Every other `Raw` block, thinking and redacted thinking are left out (lines 114 to 116). It reads no `extra`.
- **Where the blocks come from.** The OpenAI reader stores each item's id under `openai_item_id` and keeps an item that is neither a message nor a call as `Raw` (`openai/sse.rs:79` to `82` and `123`). The OpenRouter reader stores reasoning details as `Raw` and gives its text and calls an empty `extra` (`openrouter/sse.rs:133` to `158`). A tool call's id is the provider's own: the OpenAI reader takes `call_id` (`openai/sse.rs:108` and `117`), the OpenRouter reader the call's `id` (`openrouter/sse.rs:120`).
- **The session's history** is `Vec<Message>` (`session.rs:485`). Three places change it: `push_history` for a user or system message (`session.rs:2087` to `2114`), the reply (`session.rs:1321`) and a compaction (`replace_history`, `rebuild.rs:370` to `380`, called at `session.rs:1663`). A resumed session takes it from the replay (`session.rs:699`).
- **The change.** `SwitchRequest` (`session.rs:347` to `361`) names the model and its settings. `ModelSwitch` (`session.rs:402` to `462`) holds one waiting change: `request` (420) replaces it, `cancel` (435) drops it, `waiting` (440) reads it. `switch_before_request` (`session.rs:836` to `900`) runs after the next user message is flushed (`session.rs:1076` to `1077`). It loops until nothing waits. It leaves a change waiting in one case today: a compaction is needed and the request is a resend (lines 856 to 858). `switch_model` (`session.rs:903` to `946`) applies a change or an undo and writes the record. The first request after a change is a trial: refused for size, it is undone and resent on the old model (`session.rs:1269` to `1280`, `Undo` at 388 to 394). Refused for any other reason, it ends the run (`session.rs:1307`).
- **Requests go out** on `self.provider` (`session.rs:1196` and `1567`).
- **Launch** finds the keys once (`keys_and_scanner`, `launch.rs:201` to `205`; `provider_keys`, `headless.rs:282` to `299`). It builds only the lead's and the sidekick's providers (`launch.rs:465` to `470`), refuses a missing key (`launch.rs:481` to `487`), and wraps each client in the secret scan (`launch.rs:525` to `536`; `ScanningProvider`, `scanning.rs:21` to `24`). `build_provider` (`launch.rs:940` to `964`) picks the client and its default URL. The base URL and OpenRouter's zero-retention switch are read from user settings only (`settings.rs:642` to `648` and `668` to `674`). The supervisor gets a copy of the map (`launch.rs:615`) and wraps it again (`supervisor.rs:597` to `605`). The lead gets its one provider from the map (`launch.rs:550` to `553`).
- **The chat's hand-over.** Launch passes the chat two closures, one for a model's cache intent and one for its compaction threshold (`launch.rs:828` to `835`; `TuiLaunch`, `fusor-tui/src/lib.rs:84` to `118`). `Chat::start` puts them in `Controls` (`lib.rs:688` to `703`; `commands.rs:24` to `44`).
- **The command.** `commands::model` (`commands.rs:176` to `211`) parses the name. `change_model` (`commands.rs:215` to `237`) refuses another provider (lines 219 to 226), opens the warning when the session has answered a request and the history is 20,000 tokens or more (lines 227 to 235), and else calls `request_change` (`commands.rs:245` to `291`), which is the only place in the chat that builds a `SwitchRequest`.
- **The picker.** `groups(prices, lead, waiting)` (`models.rs:136` to `169`) gives one group: the lead's provider, and at OpenRouter the lead's vendor only. It leaves out a superseded model, one a newer model of the same line has replaced, unless it is the lead or the change that waits. The list of those is `SUPERSEDED` (`models.rs:70` to `73`), pairs of a provider and an id; it holds one, Anthropic's `claude-fable-5-1`. `listed(ctl, waiting)` (`models.rs:173` to `175`) calls `groups` for the session. The waiting change is read once for each draw and each key, and passed to `listed`, `visible_groups` (`models.rs:240`) and `Facts::new` (`models.rs:470`). `position` (`models.rs:297`) takes the lead: when the cursor's row has gone it lands on the model in use. The cursor and the folds are keyed by provider (`models.rs:194` to `204`). The detail line ends `sent to WHERE, as now` (`models.rs:533` to `538`). The warning's `When` row is fixed text (`models.rs:1044`); its `Sent to` row adds `, as now` unless the vendor differs (`models.rs:1032` to `1037`).
- **What the chat shows of a change.** The status line (`status.rs:43` to `47`, `app.rs:1009` to `1019`), `/status` (`commands.rs:402` to `404` and `419` to `422`), the note when a change takes effect and the note when it is dropped (`app.rs:822` to `866`). A resumed chat writes its notes before the session is reopened, from the log it has just read (`lib.rs:619` to `670`); none says where the conversation is sent.
- **Tests.** The session's switch tests are in `crates/fusor-agent/tests/compact.rs`, with their harness (`session_on`, line 214; `Opts`, line 149; the two inboxes, lines 175 and 192). Many end with `assert_eq!(rebuild_requests(..), fake.requests())` (line 478 is one): the replay must rebuild the very requests the session sent. The chat's tests build a launch in one helper (`fusor-tui/src/tests.rs:77` to `156`). The terminal rig starts the program with `--model anthropic:claude-opus-5-5` and a scripted provider named by `FUSOR_FAKE_PROVIDER` (`crates/fusor-tui/tests/terminal.rs:1880` and `1895`; `launch.rs:472` to `480`).

## Decisions the spec leaves open

- **D1. A destination is a provider and a vendor.** The vendor is empty except at OpenRouter. There it is the model id without a leading `~`, up to its first `/`; an id with no `/` has the empty vendor. Reason: the spec's definition, with the cache code's alias rule (correction 8).
- **D2. A turn starts at a request whose history ends in a user or system message, with no tool result since the last assistant message and no tool call of that message left open.** An empty history counts as a start. A user message of text alone, with no result, after an assistant message that has an open call is not a start: `[.., assistant(tool call), user("go on")]`. The calls looked at are those of the last assistant message and of the assistant messages that run up to it with no other message between them, as a paused reply and the reply that continues it are, so `[user, assistant(tool call, paused), assistant(text), user("go on")]` is not a start either. Reason: the spec's reason for the rule is that the last assistant message holds tool calls; this is the test for exactly that, and a replay can make it from the log.
- **D3. A turn starts when the person speaks** (changed by the lead on 2026-12-16, after the 2b review; it replaces "after an interrupt in the middle of a tool round, the next request is not a start"). A request is at a turn start when no tool call is open, that is, every call of the last assistant message, and of the assistant messages that run up to it with no other between them, has its result, and the last message of the flushed history, system notes aside, is a user message that carries the person's own text and not only tool results. So `[.., assistant(tool call), user(results), user("go on")]` is a start, and so is `[.., assistant(tool call), user(results and "go on")]`; `[.., assistant(tool call), user(results)]` is not, with or without text the program wrote after the results (a runtime event, a loaded instruction file); a history that ends in an assistant message is not. Text the program wrote does not count as the person speaking, but a history D2 already made a start stays one: a user message with no tool result since the last assistant message and no call of it open, whoever wrote it (a runtime event after a reply of text, a summary). Reason: under the first D3 a change applied only when the old destination returned a text-only reply that ended its turn, so a person could not leave an upstream that was failing or stalled between tool rounds: Esc, `/model`, `go on` sent the next request to the failing vendor again, and the run ended with the change lost. Leaving a failing vendor is the main reason to change vendor. The messages do not say which text a person typed (the log's `typed` does), so the session keeps one flag, `spoke`: the last user message carries typed text. It is set as each user message joins the history. The status line says `next turn` until the change applies.
- **D4. Withdrawn.** It said a resend never applies a change to another destination. A resend follows D2 like any other request. Reason: of the four resends the loop makes, the one after a paused reply (`session.rs:1349` to `1352`) has a history that ends in an assistant message, so D2 already holds the change back. The other three resend a request the provider refused: after an undo (`session.rs:1278`), after an overflow compaction (`session.rs:1295`), and a sidekick's after a rate limit (`session.rs:1264`). There no reply has joined the history. When that history is a start by D2, no tool call is open, and the change may apply. A second rule would decide nothing D2 does not.
- **D5. Each message's destination travels beside the messages**, in a new field `ModelRequest.origins`, index for index. A user or system message has none. A list shorter than the messages means none for the rest. Reason: `Message` is the log's and the Anthropic wire's own shape (`anthropic/request.rs:62`), so it cannot take a field.
- **D6. Of a turn produced at another destination, the view keeps text, tool calls and nothing else.** Thinking, redacted thinking and every `Raw` block are dropped. `extra` is emptied on text and tool calls. A text block that is empty or only whitespace is dropped too: the OpenAI reader can store one (`openai/sse.rs:85` to `97`), and Anthropic is believed to refuse one. Reason: every `Raw` block is the origin's own wire item (a reasoning item, a reasoning detail, a server tool block), and `extra` holds only what the origin's wire added; the one `extra` key any builder reads is the OpenAI item id, which the spec drops.
- **D7. A turn left with no block is left out of the view.** This is checked after D6's drops. Reason: an assistant message with no content is refused, and the OpenRouter builder already leaves one out (`openrouter/request.rs:121` to `123`).
- **D8. One id rule for the three providers: 1 to 64 characters, each a letter, a digit, `_` or `-`.** An id that does not fit is replaced by `call_` and 16 hex digits: the 64-bit FNV-1a hash of the old id's bytes. Reason: it is the strictest rule known for any of the three, so an id that passes is safe everywhere; the hash needs no new dependency and gives the same id for the call and its result.
- **D9. Ids are replaced only on calls of a turn produced at another destination, and on the results that answer them.** Reason: the spec's "only turns produced at another destination are affected". A provider's own ids go back to it untouched, whatever their shape.
- **D10. The view is one function in `fusor-provider`, called first by each of the three builders.** The plan wire of the OpenAI builder uses it too. When no message is from another destination it borrows the messages and copies nothing. Reason: one rule, and the path with no change is the old code.
- **D11. A change carries its provider client.** `SwitchRequest` gains an optional client. The chat sets it when the new model's provider is not the provider of the model on screen. The session checks it when the change takes effect. Reason: the session cannot build a client (it knows no keys or settings), and a map inside the session would be a second copy of launch's.
- **D12. A change with no usable client is dropped, and the chat says so** (decided, item 6). That is: no client given and the new model is at another provider than the session's model; or a client whose own provider is not the model's. Reason: a request must never reach a provider the model does not name. It can happen only when the chat's model is one event behind the session's.
- **D13. The keys are the ones found at launch** (decided, item 7). A key added while the chat runs is seen at the next launch. Reason: launch reads the environment and the credentials file once; the picker reads no file.
- **D14. A client that cannot be built refuses the change with launch's own words**: ``set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup` ``. Reason: one wording for one fault.
- **D15. An undo goes back to the old provider's client too.** `Undo` keeps it. Reason: the resend must go where the old model is.
- **D16. Effort, limits and the profile stay as launched.** The cache intent and the compaction threshold are the new model's, from launch's two closures, as in step 1. Reason: effort following the pair is step 3.
- **D17. Select lead lists the three built providers in a fixed order: Anthropic, OpenAI, OpenRouter** (decided, items 1 and 2). A provider is listed when at least one of its models has a price row. OpenRouter is one group, as in the spec's mock; the vendor is on the detail line and in the warning. Reason: a group in which nothing could be chosen with any key tells the person nothing. It also leaves the screens of step 1's tests, which use a table of Anthropic rows only, as they are.
- **D18. A provider with no key is one dim row that never opens**: `▸ OpenRouter (3 models)` with `no key` at the right. A filter does not open it. Its detail line gives the fix. Reason: the spec, section 1.
- **D19. "A new destination" is any destination other than the lead's now.** The warning for it is never skipped: not under 20,000 tokens, and not before the first request. Reason: the spec's wording has no exception; the chat keeps no list of where the session has been; and before the first request is exactly when a wrong choice costs nothing to stop.
- **D20. Wording.** Status line: `Opus 5.5 (GPT-6 Luna next turn)`. Warning: `  When       at the start of the next turn` and `  Sent to    OpenAI as well, from the next turn`, or `OpenAI through OpenRouter as well, from the next turn`. Picker detail line: `sent to OpenAI, from the next turn`. Notes and `/status`: see "What the person is told".
- **D21. A `local:` model is not listed.** Typed, it gets the refusal `provider local is not available yet`. Reason: launch refuses it the same way (`headless.rs:222` to `230`).
- **D22. The estimate is the same arithmetic for every provider.** Size times the new model's cache-write rate for its resolved tier. Reason: the price table has that rate for OpenAI and OpenRouter rows too.
- **D23. The trial also undoes a first request that a new destination refuses in a way that would strand the person there.** Changed by the lead on 2026-12-16, after the 2d review: it first covered the class `Invalid` alone, with any HTTP status. The rule now: when the first request after a change is refused, the model in use is at another destination than the model the trial would go back to (the change crossed providers or OpenRouter vendors), the refusal carries an HTTP status of 400 or more, and its class is one the session does not retry, the session undoes the change exactly as it does for an overflow: the old model, the old client, one `model_switch` record back, and the same request sent again there. The classes are those whose retry action is to pause or to fail (`errors.rs`, `retry_action`): `Invalid`, `Auth` (a stale key, 401 or 403), `CreditsExhausted` (402), `SpendCap`, `RetiredModel` (a model the account cannot use, 404), `SignInEnded` and `PlanLimit`. `Overloaded`, `Dropped` and `RateLimited` are retried at the new destination as before and are never undone. The chat says so in its own note, which is worded from the class and holds none of the provider's text. Reason: a session must never be left unable to continue at a provider that cannot serve it, whether because that provider refused a turn it did not produce or because the key, the credit or the model is not there. Without the undo each of these pauses or ends the run with the log's last lead record at the new provider. The status tells a provider's refusal from those the program makes itself. Two have no status: the secret scan's (`scanning.rs:41`) and the spend meter's (`session.rs:1221`). One has a 2xx status: an answer that is not an event stream, which the program makes `Invalid` with the status it came with (`anthropic/mod.rs:159`, `openai/mod.rs:208`, `openrouter/mod.rs:163`); it is not undone and ends the run as before. A change inside the destination is not undone for any of them: there the provider refused its own turns, its own key or its own model, and the old model would meet the same.
- **D24. A superseded model is not listed at any provider unless it is in use or waiting.** `SUPERSEDED` is keyed by provider: an entry is a provider and an id, and it hides that id in that provider's group only. A row is shown when its model is the lead, or the change that waits, at that same provider. An id with the same name at another provider, or the same model reached through OpenRouter, is another entry and needs its own. Today the list holds Anthropic's `claude-fable-5-1` alone, so no OpenAI or OpenRouter row is hidden. Reason: pull request 177's rule, said once for every group.

## Decided by the lead

The planner left eight points for the owner. The lead took the plan's default for each on 2026-12-16, and they were shown to the owner. Each is recorded here with its reason.

1. **OpenRouter is one group, with the vendor on the detail line** (D17). Reason: it is the spec's mock, and one group per vendor would make the list grow with every vendor priced.
2. **A provider with no priced model is not listed** (D17). Reason: a group in which nothing could be chosen with any key tells the person nothing.
3. **The turn-start rule** (D2 and D3). Reason: it is the test for the spec's own reason, that the last assistant message holds tool calls, and a replay can make it from the log. D3 was changed by the lead on 2026-12-16, after the 2b review: a turn starts when the person speaks, so a change made after an interrupt applies with their next message.
4. **"A new destination" is any destination other than the lead's now, so the warning is never skipped** (D19). Reason: the spec's wording has no exception, and the chat keeps no list of where the session has been.
5. **One tool-call id rule for the three providers** (D8). Reason: an id that passes the strictest known rule is safe everywhere.
6. **A change with no usable client is dropped with a note** (D12). Reason: a request must never reach a provider the model does not name.
7. **Keys are read once, at launch** (D13). Reason: the picker reads no file, and launch already reads the environment and the credentials file once.
8. **No release between 2b and 2e.** Reason: until 2e a typed change of OpenRouter vendor under 20,000 tokens is not asked about, though from 2b it waits and from 2c it changes what is sent.

Four more rulings came with the review of this plan, the same day:

- A first request refused as invalid after a change of destination is undone (D23).
- A resend follows the turn rule like any request; D4 is withdrawn.
- A resume that sends the conversation to another destination than it was last at says so in one chat note (2e, Task 13). That a resume goes back to the first model at all is fixed in step 4.
- The three live checks, and the fourth this revision adds, gate the first release that holds 2e.

One more came with the review of 2d, the same day:

- The undo covers every first-request refusal that would strand the person at the new destination: an HTTP status of 400 or more and a class the session does not retry (D23, extended).

## The design the parts share

### The destination

A new file, `crates/fusor-provider/src/destination.rs`:

```rust
/// Where a model's requests are sent: its provider and, at OpenRouter, the upstream vendor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Destination {
    pub provider: ProviderId,
    /// Empty except at OpenRouter.
    pub vendor: String,
}

impl Destination {
    pub fn of(model: &ModelRef) -> Self;
    pub fn at(provider: ProviderId, model: &str) -> Self;
}
```

`of` calls `at`. `at` applies decision D1. `lib.rs` exports the type as `fusor_provider::Destination`. This is the one function. The session uses it for the turn rule and for each reply's origin. The builders use it for the view. The chat uses it for the picker's detail line, the warning's rows, the status line and the notes.

### When a change takes effect

In `switch_before_request` (`session.rs:836`), after the check for the model in use (lines 839 to 842) and before anything else:

```rust
let crosses = Destination::of(&request.model) != Destination::of(&self.cfg.model);
if crosses && !self.at_turn_start() {
    break;
}
```

`at_turn_start` is decisions D2 and D3 (D3 as changed on 2026-12-16): take the messages after the last assistant message. False when that assistant message exists and no user message follows it, or when a tool call has no result among them: a call of that assistant message, or of the assistant messages that run up to it with no other message between them. Else true when the session's `spoke` flag says the last user message carries the person's text, or when none of those messages holds a `ToolResult` block.

What follows from it:

- **Inside the destination** nothing changes: the two new lines are not reached.
- **To another destination, in the middle of a turn,** the loop stops and the change stays in the slot. `waiting()` still returns it, so the status line shows it. `request` replaces it and `cancel` drops it, as for any waiting change. Choosing the model in use cancels it (`commands.rs:284` to `285`).
- **A request in flight is never cancelled.** The change is looked at only when the next request is built. The reply in flight joins the history and is charged at the old model's price (`session.rs:1312` to `1321`).
- **At the start of the next turn** the loop goes on as today: the size check, a compaction on the old model if asked or needed, the record, the trial.
- **A resend has no rule of its own** (D4, withdrawn). `resent` is not read by the new lines. The one place that reads it stays as it is: a change that needs a summary first waits for the next ordinary request (`session.rs:854` to `858`).

### The view of the history

`ModelRequest` gains:

```rust
/// The destination that produced each message, index for index with `messages`. `None`,
/// or no entry, for a message no model produced. Such a message is sent as it is.
pub origins: Vec<Option<Destination>>,
```

A new file, `crates/fusor-provider/src/view.rs`, with one function:

```rust
pub(crate) fn messages(req: &ModelRequest, provider: ProviderId) -> Cow<'_, [Message]>
```

The request's own destination is `Destination::at(provider, &req.model)`. A message is **foreign** when it has an origin and the origin is not that destination. The rule, which is the spec's table:

| Part of the history | Own turn, or no origin | Foreign turn |
| --- | --- | --- |
| Text | as stored | the text, with `extra` emptied; dropped when empty or only whitespace |
| Tool call | as stored | name and input as stored; `extra` emptied; the id by D8 |
| Tool result | as stored, but for its id when the call's id was replaced | the same |
| Thinking, redacted thinking | as stored | dropped |
| `Raw` (reasoning items, reasoning details, anything else) | as stored | dropped |
| A turn with nothing left after the drops | | left out |

- With no foreign message the function returns `Cow::Borrowed(&req.messages)`.
- Else it walks the messages once, in order. It keeps a map from each replaced id to its new id. A tool result anywhere after is given the new id when its `tool_use_id` is in the map.
- The log is never read or written here. The session's history is never changed. So a later request to the first destination finds its own turns own again, and they go out as stored: thinking with its signature, reasoning items, item ids.

Each builder calls it once and reads the result where it read `req.messages`:

- `anthropic/request.rs:62`: `"messages": view::messages(req, ProviderId::Anthropic)`.
- `openai/request.rs:201`: the loop runs over `view::messages(req, ProviderId::OpenAi).iter()`.
- `openrouter/request.rs:163`: the loop runs over `view::messages(req, ProviderId::OpenRouter).iter()`.

What each builder does with an own turn is untouched. So the OpenAI builder still leaves out thinking, and the OpenRouter builder still leaves out a `Raw` block that is not a reasoning detail, as today.

**Who fills `origins`.**

- The session keeps `origins: Vec<Option<Destination>>` beside `history`, the same length at all times. `push_history` adds `None` (`session.rs:2111`). The reply adds `Some(Destination::of(&self.cfg.model))` (`session.rs:1321`). A compaction replaces the first `n` with one `None`. The ordinary request sends a copy of the whole list. The summary's request sends the first `n` and one `None` for its instruction.
- `replace_history` (`rebuild.rs:370`) takes the origins as a third list and splices it the same way, so the session and the replay cannot differ.
- `Replay` (`rebuild.rs:114`) gains `origins` and the lead model in use. `step` (`rebuild.rs:204`) sets the lead at `SessionStarted`, `SessionResumed` and a `ModelSwitch` with `role: Lead`. A `HistoryMessage` adds `None`. An ordinary `ModelTurn` adds `Destination::at(lead.provider, &turn.model)`: the lead's provider, and the vendor of the bare id the turn itself logged. It adds `None` when the log has named no model yet. The turn's own id is used because a log older than step 1 holds changes of OpenRouter vendor with no `model_switch` record; the lead in use would file those turns under the starting vendor. In the live session the two are equal: the request's model is `self.cfg.model.model` (`session.rs:1096`). `Turn` (`rebuild.rs:104`) carries the origins of its messages, and `rebuild_requests` (`rebuild.rs:89`) puts them in the request.
- A resumed session takes the list from the replay with the history (`session.rs:699`).

Every existing test that compares `rebuild_requests` with the requests the session sent now also proves that the replay's origins are the session's.

### The provider at the change

`SwitchRequest` gains:

```rust
/// The client for the new model's provider, when it is not the one the session uses.
pub provider: Option<Arc<dyn Provider>>,
```

`SwitchRequest::new` sets it `None`. The struct stays `Clone`.

In `switch_before_request`, after the turn rule and before the size check:

- a client is given and its `id()` is the model's provider: usable;
- none is given and the model's provider is `self.cfg.model.provider`: usable, the session keeps its client;
- else: the change is taken out of the slot and dropped with the new `SwitchDrop::NoProvider` (D12). No summary is asked for, no record is written, nothing changes.

`switch_model` (`session.rs:903`) puts a given client in `self.provider` and keeps the old one in `Undo`, which gains a `provider` field. The undo (`session.rs:1273` to `1277`) passes it back in its `SwitchRequest`. So the trial's resend goes to the old provider.

**The trial undoes two kinds of refusal** (D23, extended after the 2d review). The arm that undoes (`session.rs:1269` to `1280`) fires today when the class is `ContextOverflow` and a trial is held. It now also fires when all of these hold:

- the class is one the session does not retry: `retry_action` (`errors.rs`) gives `Pause` or `Fail`. That is `Invalid`, `Auth`, `CreditsExhausted`, `SpendCap`, `RetiredModel`, `SignInEnded` and `PlanLimit`. `Overloaded`, `Dropped` and `RateLimited` are retried as today;
- the error's `status` is 400 or more: a provider answered the request with an HTTP error (`anthropic/mod.rs:144`, `openai/mod.rs:187` on, `openrouter/mod.rs:148`). An error that arrives inside a stream has no status (`openai/sse.rs:28`) and is not undone. Nor is a 2xx answer that is not an event stream, which the program itself makes `Invalid` with its 2xx status;
- a trial is held, and `Destination::of` of its model is not `Destination::of(&self.cfg.model)`.

The two status conditions are one function, `strands` (`session.rs`).

What it does is the same in both cases: `switch_model` with the trial's model, price, settings and client, then `resend = true`. The trial is spent, so a second refusal ends the run as today. The live event says which refusal it was: `LiveEvent::ModelSwitched.undone` (`live.rs:76`) changes from `bool` to `Option<ErrorClass>`, `None` for a change and the refusal's class for an undo. `switch_model`'s last parameter changes the same way. The log gains nothing: the refused attempt is already a `ProviderError` record with its class (`session.rs:1147` to `1160`), and the undo is a `model_switch` record like any other.

Launch builds the client. In `crates/fusor-code/src/launch.rs`:

```rust
/// One provider client as every launch builds it: the key found at launch, the base URL
/// and the zero-retention setting from user settings, inside the secret scan. An error is
/// the sentence to show.
fn scanned_provider(
    provider: ProviderId,
    keys: &ProviderKeys,
    settings: &MergedSettings,
    scanner: &Arc<Scanner>,
) -> Result<Arc<dyn Provider>, String>
```

- A provider that is not built (only `Local`, `launch.rs:962`): `Err` with `build_provider`'s text, `provider local is not available yet`. This is checked first.
- No key: `Err` with the text launch prints today, less its `fusor: ` prefix (`launch.rs:484`).
- Launch's own loop (`launch.rs:525` to `536`) calls it. So does the closure below. There is no second way to build a client.

`Launch` gains one field, handed to the chat as `TuiLaunch.providers`:

```rust
/// The provider clients a change of the lead may use.
#[derive(Clone)]
pub struct LeadProviders {
    /// The providers with a key at launch.
    pub keyed: BTreeSet<ProviderId>,
    /// The client for a provider: launch's own when launch built one, else built now, once.
    pub build: Arc<dyn Fn(ProviderId) -> Result<Arc<dyn Provider>, String> + Send + Sync>,
}
```

The closure owns a copy of launch's map, the keys, the settings and the scanner. It returns the map's client when there is one. Else it calls `scanned_provider` and keeps the result in its own copy. The supervisor's map was copied earlier (`launch.rs:615`) and is never touched: a sidekick session gets the client its model names from that map, as today, and the lead's change reaches no sidekick.

### Cost

Nothing new is stored. After a change the session prices with the new model's row (`session.rs:911`), a failed attempt is logged with the full model reference (`session.rs:1150`), and a turn's cost is logged with the turn (`session.rs:1328`). A resume sums the logged costs and prices failures at the model the switch records name (`rebuild.rs:32` to `62`). Stats keys a turn at the provider the last lead record names (correction 1). 2d proves all three with a session that really changes provider.

### What the person is told, and when

Where the conversation and the code in it are sent changes with this step. Six things say so while the chat runs, four of them before anything is sent. A seventh says so at a resume:

| When | Where | Text |
| --- | --- | --- |
| Before choosing | The picker's detail line | `gpt-6-luna · 1,050k window · sent to OpenAI, from the next turn` |
| Before the change is asked for | The warning, never skipped (D19) | `  When       at the start of the next turn` and `  Sent to    OpenAI as well, from the next turn` |
| At the answer | A note in the chat | `model: openai:gpt-6-luna from the next turn. From then this conversation, and the code in it, is sent to OpenAI. It may have nothing cached there, so its first request may re-read the whole conversation.` |
| While it waits | The status line and `/status` | `Opus 5.5 (GPT-6 Luna next turn)`; `next: openai:gpt-6-luna, from the next turn`; `code will go to: openai (lead gpt-6-luna)` |
| When it takes effect | A note in the chat | `model: now openai:gpt-6-luna. This conversation is now sent to OpenAI.` |
| After | `/status` | `code goes to: openai (lead gpt-6-luna)`, as today's line with the new model |
| At a resume that moves it | A note in the chat | `this session was last on openai:gpt-6-luna. It resumes on anthropic:claude-opus-5-5, so this conversation is now sent to Anthropic. The first request there may re-read the whole conversation.` |

After `c`, the note at the answer is `model: openai:gpt-6-luna from the next turn, after the conversation is compacted on anthropic:claude-opus-5-5. From then it is sent to OpenAI.` The names are `sent_to` of the destination: `Anthropic`, `OpenAI`, `OpenRouter`, or `OpenAI through OpenRouter`.

**After an undo** the note has three parts:

- `model: back to anthropic:claude-opus-5-5.`, as today;
- the refusal: `openai:gpt-6-luna refused the conversation as too long for its window.`, as today, or for D23 a sentence worded from the class, which says what to fix: `openai:gpt-6-luna refused the request as invalid.`, `refused the key.` (`Auth`), `has no credit.` (`CreditsExhausted`), `does not offer that model.` (`RetiredModel`), `has reached its spend limit.` (`SpendCap`), `ended the sign-in.` (`SignInEnded`), `has reached the plan's limit.` (`PlanLimit`). The class is all it holds. The provider's own text is in the log's `ProviderError` record, redacted, and is not shown;
- when the undo crossed destinations, ` This conversation is sent to Anthropic again.`

The last part speaks of the lead's conversation only. It does not say that nothing more goes to the other provider, because that can be false: the sidekick may be there (`default_pairing` puts it on `openai:gpt-6-luna`, `fusor-provider/src/pairing.rs:68` to `73`), and another change to that destination may still wait, since the undo does not clear the slot.

**A repository's settings cannot cause it.**

- A `SwitchRequest` is built in one place in the chat, `request_change` (`commands.rs:245`). It is reached from the typed command and from the picker's and the warning's keys, and from nowhere else. Commands run only from the person's input line (`commands::run`, `commands.rs:116`).
- No setting is read after launch. Step 2 adds no settings key.
- The client is built from the key found at launch and from two settings that are honoured only from the person's own file: the base URL (`settings.rs:644`) and OpenRouter's zero-retention switch (`settings.rs:670` to `672`).
- Nothing switches on an error, a rate limit or a price. The one change the session makes by itself is the undo, for a first request refused as too long or (D23) refused by a new destination in a way the session does not retry. It goes back to where the conversation already was, and never to a third place.

**Permissions do not move.** The permission mode, the sandbox setting, approvals, limits and routing are untouched. `crates/fusor-policy` is frozen. Do not touch it.

---

## Part 2a: the builders' bytes and the destination

**Base:** `main` with pull request 177 merged. Pull request 177 changes no file under `crates/fusor-provider`, so the fixture's bytes are those of `93eab4e`.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-provider/tests/request_pin.rs` (new) | The pin test. |
| `crates/fusor-provider/tests/fixtures/request_pin.jsonl` (new) | Six lines of bytes, captured at the base commit. |
| `crates/fusor-provider/src/destination.rs` (new) | `Destination`. |
| `crates/fusor-provider/src/lib.rs` | `pub mod destination;` and `pub use destination::Destination;`. |
| `crates/fusor-provider/tests/destination.rs` (new) | Its tests. |
| `crates/fusor-tui/src/models.rs` | The private `vendor` is replaced by `Destination`. |
| `crates/fusor-tui/src/models/tests.rs` | One test. |

Nothing else. No builder file is in this part's diff. `crates/fusor-policy` is frozen.

### Task 1: pin the three builders

This task comes first, and is finished before any other file is touched. It follows `crates/fusor-provider/tests/openai_key_pin.rs`.

**Change.** `request_pin.rs` builds one history that holds every kind of block, and sends it to every builder.

The history, as `pin_history() -> Vec<Message>`:

1. A user message with one text block.
2. An assistant message with, in this order: a `Thinking` block with a signature; a `RedactedThinking` block; a `Raw` OpenAI reasoning item (`{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"}`); a `Raw` block of type `reasoning.text`; a `Raw` block of type `reasoning.encrypted`; a `Raw` block of an unknown type; a `Text` block whose `extra` holds `openai_item_id` and one other key; a `ToolUse` for `read` whose `extra` holds `openai_item_id`; a `ToolUse` for `apply_patch` whose `extra` holds `openai_item_id`; a `ToolUse` whose input is `{"__invalid_json__": "{\"path\": "}` (`INVALID_JSON_KEY`, `anthropic/sse.rs:20`) and whose `extra` is empty; a `ToolUse` whose id is `tool:0/read+1`; a `ToolUse` whose id is 70 characters long.
3. A user message with a `ToolResult` for each of the five calls, one of them with `is_error: true`, then a text block.
4. A system message with one text block.
5. An assistant message with one text block and empty `extra`.
6. A user message with one text block.

The request around it is `pin_request()` of `openai_key_pin.rs` (lines 12 to 47), with these messages: two tools, one of them `apply_patch`, the long cache intent, a session key.

The six fixture lines, in this order:

| Line | Builder | Model |
| --- | --- | --- |
| 1 | `anthropic::build_body` | `claude-opus-5-5` |
| 2 | `openai::build_body` | `gpt-6-luna` |
| 3 | `openai::build_plan_body` | `gpt-6-luna` |
| 4 | `openrouter::build_body`, `zdr` false | `anthropic/claude-opus-5.5` |
| 5 | `openrouter::build_body`, `zdr` false | `openai/gpt-6-luna` |
| 6 | `openrouter::build_body`, `zdr` true | `~anthropic/claude-opus-5.5` |

**Capturing the fixture.** Write the test file first. Add a second, ignored test that writes the six lines, each `serde_json::to_vec` of a body, to the fixture file. Run it once. Delete it. The builders are not yet touched, so the lines are the base commit's bytes.

**Test:** `request_bytes_are_unchanged_without_a_switch` (spec).

- For each of the six, `serde_json::to_vec` of the body equals the fixture line, byte for byte. The file has exactly six lines.
- Then, as `openai_key_pin.rs` does from line 133: a local mock server answers 401. One request is sent through `AnthropicProvider` and one through `OpenRouterProvider` (lines 1 and 4). For each, the body that arrived equals the fixture line, and the headers are the ones the provider sets: `x-api-key`, `anthropic-version` and `content-type` for Anthropic (`anthropic/mod.rs:99` to `116`); `authorization` and `content-type` for OpenRouter (`openrouter/mod.rs:106` to `120`). The OpenAI key path is already pinned on the wire by `api_key_request_bytes_are_unchanged`.

This test is not edited again in step 2, except in 2c, which adds one field to its request literal and one test beside it.

**Verify:** `cargo test -p fusor-provider --test request_pin`.

### Task 2: the destination

**Change.**

- `destination.rs` as in "The destination".
- In `crates/fusor-tui/src/models.rs`: delete `vendor` (lines 107 to 109). Rename the private `destination` (lines 119 to 124) to `sent_to(&Destination) -> String`, with the same two forms: `VENDOR through OpenRouter` when the vendor is not empty, else the provider's name. The vendor test in `groups` (lines 143 to 144) and the warning's `Sent to` row (lines 1032 to 1037) compare `Destination::of` of the two models. The superseded rule in `groups` is not touched. What they show does not change, but for one case: a `~` alias now has its vendor's name.

**Tests,** in `crates/fusor-provider/tests/destination.rs`:

- `the_destination_is_the_provider_and_at_openrouter_the_vendor`: `anthropic:claude-opus-5-5` and `anthropic:claude-sonnet-5-5` are one destination. `openai:gpt-6-luna` is another. `openrouter:anthropic/claude-opus-5.5` and `openrouter:anthropic/claude-haiku-5.5` are one; `openrouter:openai/gpt-6-luna` is another; neither is `anthropic:` or `openai:`. A direct model's vendor is empty, even when its id holds a `/`.
- `a_latest_alias_has_its_vendors_destination`: `openrouter:~anthropic/claude-opus-5.5` equals `openrouter:anthropic/claude-opus-5.5`.
- `an_openrouter_id_with_no_slash_has_the_empty_vendor`: `openrouter:plain` equals `openrouter:other`, and neither equals `openrouter:openai/gpt-6-luna`.

In `crates/fusor-tui/src/models/tests.rs`:

- `an_alias_row_names_its_vendor`: with the lead `openrouter:~anthropic/claude-opus-5.5` and a price row for it, the detail line ends `sent to Anthropic through OpenRouter, as now`.

Existing tests: none changes. `at_openrouter_the_picker_lists_only_the_leads_vendor` (`models/tests.rs:1054`) and the superseded-model tests (`models/tests.rs:3744` on) must pass as they are.

**Verify:** `cargo test -p fusor-provider --test destination`, `cargo test -p fusor-tui --lib models::`.

### Verifying 2a

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --workspace --tests
cargo test -p fusor-provider
cargo test -p fusor-tui --lib models::
cargo test -p fusor-tui --lib -- --skip panel:: --skip landings:: --skip quit:: --skip resume::
```

The first two are the pre-commit hook (`.githooks/pre-commit`). The third is CI's second lint job; it also compiles the terminal rig's tests. `cargo test -p fusor-provider` starts mock servers on the local machine and makes no other connection. If the sandbox refuses a local port, say so in the hand-back.

**The builder's sandbox cannot run** tests that start a process or need git. The integrator runs `cargo test -p fusor-tui --lib` as a whole. The builder cannot commit; the integrator commits through the hooks.

### How the reviewer checks 2a

1. The diff touches only the files in the table. No file under `src/anthropic`, `src/openai` or `src/openrouter` is in it.
2. The fixture is the base commit's bytes: check out `93eab4e`, copy in `request_pin.rs` and the fixture alone, and run the test. It passes.
3. The history holds every block kind in the list, and the test compares bytes, not parsed values.
4. `Destination` is the only place that reads a vendor out of a model id in `fusor-provider/src/destination.rs` and `fusor-tui/src/models.rs`. `cache.rs` is not changed.
5. Reproduce one claim: stop dropping the `~` in `Destination::at`, and see `a_latest_alias_has_its_vendors_destination` fail.

---

## Part 2b: when a change takes effect

**Base:** 2a's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-agent/src/session.rs` | `at_turn_start`; the two lines in `switch_before_request`; doc comments; one test in its test module. |
| `crates/fusor-agent/tests/compact.rs` | Tests, and one inbox for them. |
| `crates/fusor-agent/tests/resume.rs` | One test (D3). |
| `crates/fusor-agent/tests/hooks.rs` | One test changed (correction 7). |
| `crates/fusor-tui/src/commands.rs` | The free function `change_time`, and `Controls::change_time` over it; `next turn` in the note and in `/status`. |
| `crates/fusor-tui/src/app.rs` | `status_parts` passes the whole text for a waiting change. |
| `crates/fusor-tui/src/status.rs` | `facts` shows that text. |
| `crates/fusor-tui/src/models.rs` | `next turn` on the detail line, in the warning's `When` row and in its Esc hint. |
| `crates/fusor-tui/src/tests.rs`, `src/commands/tests.rs`, `src/models/tests.rs` | Tests. |
| `CHANGELOG.md` | One entry. |

### Task 3: the turn rule

**Change,** in `session.rs`:

- `fn at_turn_start(&self) -> bool`, by decisions D2 and D3.
- `at_turn_start` calls a free function over `&[Message]` and the `spoke` flag (D3), so its test needs no session.
- The two lines of "When a change takes effect", in `switch_before_request` after line 842.
- The doc comments of `ModelSwitch` (lines 396 to 400) and `switch_before_request` (lines 830 to 835) say when a change to another destination applies.

**Tests,** in `crates/fusor-agent/tests/compact.rs`. Add two price rows to a copy of `prices()` (line 78), keyed `openrouter:anthropic/claude-opus-5.5` and `openrouter:openai/gpt-6-luna`, and a helper that starts a session on the first with a `FakeProvider::with_id(ProviderId::OpenRouter)`. `session_on` (line 214) always starts on the file's first model, so the helper needs its own call to `Session::new`. Add an inbox that runs an action at the first safe point, as `AtSafePoint` does (line 175), and answers the first end of turn with one human message, as `Waits` does (line 192).

- `a_change_of_openrouter_upstream_waits_for_the_next_turn` (spec): the script is a tool call, `end("one")`, `end("two")`. The change to the OpenAI upstream is asked for at the first safe point, between the two requests of turn one. The three requests name the Anthropic upstream, the Anthropic upstream, the OpenAI upstream. After the second request `waiting()` still returns the new model. The log holds `ModelTurn`, `ModelTurn`, `ModelSwitch`, `ModelTurn` in that order. `rebuild_requests` equals the requests sent.
- `a_change_inside_the_destination_still_applies_between_tool_rounds`: the same script, a change from `anthropic/claude-opus-5.5` to `anthropic/claude-haiku-5.5` (add its price row). The second request names the new model.
- `a_waiting_change_of_destination_can_be_replaced_or_cancelled`: as above, then before the end of turn one: `cancel()` returns true and the third request names the old model, with no record. In a second run, a `request` for a model inside the destination replaces it and applies at the very next request.
- `a_change_of_destination_made_before_the_first_request_applies_to_it`: asked for before `run`. The first request names the new model.
- `after_a_tool_round_cut_short_the_persons_prompt_applies_a_change_of_destination` (D3, as changed on 2026-12-16; it was `after_a_tool_round_cut_short_a_change_of_destination_waits_one_more_turn`), in `crates/fusor-agent/tests/resume.rs`, which needs no interrupt: a session that stopped with a tool call unanswered is resumed, so its history ends with the answering message (`session.rs:731` to `757`) and then the new prompt. The session is on the OpenRouter models of the tests above, with a fake of that provider. A change to the other vendor is asked for before `run`. The first request, which carries the error result and the prompt, names the new model. The log holds one `model_switch` record, before that request's turn, and the rebuilt requests equal the sent ones.
- `after_an_interrupt_a_change_of_destination_applies_when_the_person_speaks` (D3), in `compact.rs`: a tool call, then an interrupt, either of the request that carries the results or of the call itself; the change is asked for while the session waits, and the person's `go on` follows. The next request names the new model, with one record before it.
- `between_tool_rounds_only_the_persons_message_starts_a_turn` (D3): a safe point between two tool rounds brings a person's message, and the change applies at that request; it brings a runtime event, and the change waits for the next turn.
- `a_change_of_destination_waits_through_a_paused_reply` (D2): a tool call, a paused reply, two ends of turn. The four requests name old, old, old, new.
- `a_turn_starts_only_where_no_tool_call_is_open` (D2, D3), in the test module of `session.rs`, on `at_turn_start` taken out as a function of the messages and the flag. It holds every shape a user message enters the history in: the prompt; a message after a reply of text, a person's or the runtime's; a summary alone and before a kept tail; a system note last; a reply last; results alone, with program text, with the person's text, and followed by a message of either; a call with no result; a call with no result and a reply of text after it.

No test is named for a resend. D4 is withdrawn, so `resent` has no part in the rule, and the case a resend test was meant to hold, the paused reply, is the first of that test's cases that are not a start. The other path was to keep `resent ||` and test it from an undo's resend or an overflow compaction's. It was not taken: on both, the history is a real start, with no reply and no open tool call, so the clause would hold back a change with nothing to protect.

Existing tests that must pass unchanged, and what each proves: `a_switch_writes_one_model_switch_record_when_it_takes_effect` (`compact.rs:413`): a change inside the destination still applies between two tool rounds of one turn. `switched_model_is_used_from_the_next_request` (`lead_loop.rs:2001`): one asked for before the first request applies to it. Every test from `compact.rs:481` to `1292`: the size check, the compaction, the trial and the undo are untouched.

In `crates/fusor-agent/tests/hooks.rs`: `a_model_switch_between_openrouter_upstreams_resolves_the_tier_again` (line 935) changes. The change is now asked for before `run` and not from `before_call`; the script is one `end("done")`. It asserts that the one request, built with `openrouter::build_body`, has `prompt_cache_options.ttl` `12h`, and that the logged tier is `H12`. A second session, with no change, asserts `cache_control.ttl` `1h` and `H1`. Rename it `a_change_of_openrouter_upstream_resolves_the_tier_again`. The reason: the vendor change no longer applies between tool rounds; what the test is for, the tier, is still held.

**Verify:** `cargo test -p fusor-agent --test compact`. Try `cargo test -p fusor-agent --test hooks a_change_of_openrouter_upstream`: that one test starts no process.

### Task 4: the chat says `next turn`

**Change.**

- `change_time(lead: &ModelRef, model: &ModelRef) -> &'static str`, a free function in `commands.rs`: `next turn` when `Destination::of(model) != Destination::of(lead)`, else `next request`. `Controls::change_time(&self, model)` calls it with the model on screen. (As built; the plan first named a `Controls::crosses` that returned the comparison.)
- `Status::facts` (`status.rs:43`): `next` is now the whole text in the brackets. `App::status_parts` (`app.rs:1013`) passes `NAME next turn` when the waiting change crosses, else `NAME next request`. The one other caller passes `None` (`tests.rs:1571`).
- `request_change` (`commands.rs:274` to `283`): both notes say `from the next turn` in place of `from the next request` when the change crosses.
- `status` (`commands.rs:403`): `next: REF, from the next turn` when it crosses.
- `models.rs`: the detail line's `waits for the next request` (`WAITS`, line 453) is `waits for the next turn` for a row that crosses. The warning's `When` row (line 1044) is `at the start of the next turn` when the target crosses. The Esc hint (line 979) says `next turn` when the change that waits crosses.
- `CHANGELOG.md`, under `[Unreleased]`, `Changed`: at OpenRouter, a change to a model of another upstream vendor now takes effect at the start of the next turn, not between two tool calls of the turn in progress; the status line shows it as `(NAME next turn)`.

**Tests.** In `commands/tests.rs`, with a launch on the bundled price table and the lead `openrouter:anthropic/claude-opus-5.5`:

- `the_status_line_says_next_turn_for_a_waiting_change_of_destination`: after `/model openrouter:openai/gpt-6-luna` the status line holds `Opus 5.5 (GPT-6 Luna next turn)`, the note holds `from the next turn`, and `/status` holds `next: openrouter:openai/gpt-6-luna, from the next turn`. After `/model openrouter:anthropic/claude-haiku-5.5` in its place, all three say `next request`.

In `models/tests.rs`:

- `the_warning_says_when_a_change_of_destination_takes_effect`: the row function with an OpenRouter lead and a target of another vendor gives `  When       at the start of the next turn`; with a target of the same vendor, `  When       at the next request`.
- `a_waiting_row_of_another_destination_says_next_turn`.

Existing tests: `the_warning_fits_10_rows_and_80_columns` (`models/tests.rs:2643`) asserts only the `Sent to` row for the other vendor; it passes unchanged. `a_detail_line_that_cannot_fit_is_cut_with_an_ellipsis` (line 1402) waits inside the vendor; unchanged. If another test fails, stop and report it.

**Verify:** `cargo test -p fusor-tui --lib commands::`, `cargo test -p fusor-tui --lib models::`.

### Verifying 2b

The seven commands of 2a, and:

```sh
cargo test -p fusor-agent --lib
cargo test -p fusor-agent --test compact --test rebuild --test resume
cargo test -p fusor-tui --lib commands::
```

**Integrator only:**

- `cargo test -p fusor-agent --test hooks --test lead_loop`: they run shell commands.
- `cargo test -p fusor-supervisor`: it builds sessions on the changed `Session`.
- `cargo test -p fusor-tui --lib` as a whole, and `cargo test -p fusor-tui --features test-rig --test terminal`.
- `cargo test -p fusor-code` as a whole.

### How the reviewer checks 2b

1. In `session.rs` the diff is `at_turn_start` and the function it calls, two lines in `switch_before_request`, one test and comments. The two lines come after the check for the model in use and before the threshold is read.
2. `at_turn_start` reads the history and one flag, `spoke` (D3, as changed on 2026-12-16), which only `push_history` and an accepted compaction write. The two lines do not read `resent`.
3. The chat holds nothing new: `change_time` is worked out from the model on screen and the model asked for at each use.
4. No test of a change inside the destination changed.
5. The `hooks.rs` test still asserts both tiers.
6. Reproduce one claim: remove the two lines and see `a_change_of_openrouter_upstream_waits_for_the_next_turn` fail on the second request's model.

---

## Part 2c: the view of the history

**Base:** 2b's merge commit.

**Noted for 2c** (2b's second review). Once the view drops foreign reasoning, the last assistant message of a request to Anthropic may be a tool-call message with no thinking block, sent with thinking on: a turn another destination produced, whose calls the results after it answer. Whether the API refuses that is not known here. It needs a live or a recorded check before the release that holds 2e.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-provider/src/provider.rs` | `ModelRequest.origins`. |
| `crates/fusor-provider/src/view.rs` (new) | `messages`, the id rule. |
| `crates/fusor-provider/src/lib.rs` | `mod view;`. |
| `crates/fusor-provider/src/{anthropic,openai,openrouter}/request.rs` | Each reads the view: one line in the first, the loop's source in the other two. |
| `crates/fusor-provider/tests/view.rs` (new) | The view's tests. |
| `crates/fusor-provider/tests/request_pin.rs` | The field in its literal; one test. |
| `crates/fusor-agent/src/session.rs` | `origins` beside `history`. |
| `crates/fusor-agent/src/rebuild.rs` | `Replay.origins`, the lead in use, `Turn.origins`, `replace_history`. |
| `crates/fusor-agent/src/size.rs` | The field in its literal. |
| `crates/fusor-agent/tests/{compact,rebuild,resume}.rs` | Tests; the field in the literal of `resume.rs`. |
| `crates/fusor-agent/tests/hooks.rs`, `crates/fusor-provider/tests/{anthropic,cache,errors,openai,openai_key_pin,openai_plan,openrouter}.rs` | The field in each `ModelRequest` literal: `origins: Vec::new()`. Nothing else. `openai_plan.rs` came with pull request 175 and holds two; `cargo build --workspace --tests` fails without it. |
| `CHANGELOG.md` | One entry. |

### Task 5: the view

**Change.**

- `ModelRequest.origins` as in "The view of the history". Add `origins: Vec::new()` to each of the 28 literals in the test files above. The four literals in `fusor-agent/src` (two in `session.rs`, one each in `rebuild.rs` and `size.rs`) are Task 6's.
- `view.rs`: `messages` by the table, with the empty-text drop made before the test for a turn with nothing left, `fits(id: &str) -> bool` and `derived(id: &str) -> String` by D8. FNV-1a over the id's bytes: start `0xcbf29ce484222325`; for each byte, xor then multiply by `0x100000001b3`, wrapping. The new id is `format!("call_{hash:016x}")`.
- The three builders read the view, as in "The view of the history". In the OpenAI builder the set of native patch calls (`patch_calls`, `openai/request.rs:200`) is filled from the view, so a replaced id pairs its call with its result.

**A trailing foreign tool round** (2b review, minor 4; added by the lead on 2026-12-16). Since D3 changed, a change to another destination can apply while the history ends in the old destination's tool round: `[.., assistant(tool call), user(results), user("go on")]`, or the results and the person's text in one message. The view must handle that tail, with tests: a foreign assistant message whose calls are answered by real results; one answered by synthetic results (`interrupted by the user before this call ran`, `interrupted: the session stopped before this call finished`); and a foreign paused turn, an assistant message of text with no call that a later turn follows. Each call keeps its result, by D8 and D9, on all three builders; no builder is sent a call without its result or a result without its call.

**Tests,** in `crates/fusor-provider/tests/view.rs`. One helper builds a request for a provider and model around a list of messages and origins. Three more name the destinations: `anthropic()`, `openai()`, `routed(vendor)`. The bodies are read as JSON.

- `openai_reasoning_items_are_not_sent_to_anthropic` (spec): an assistant message with origin `openai()` holds a `Raw` reasoning item, text with an item id and a call with an item id. The Anthropic body's message has two blocks, the text and the call; no block has the type `reasoning`; the string `openai_item_id` and the item ids are nowhere in the body.
- `anthropic_thinking_is_not_sent_to_openai_or_openrouter` (spec): an assistant message with origin `anthropic()` holds thinking, redacted thinking, text and a call. Neither the OpenAI body nor the OpenRouter body holds the thinking text, the signature or the redacted data. Both hold the text and the call.
- `openrouter_reasoning_details_are_not_sent_to_anthropic_or_openai` (spec): origin `routed("anthropic")`, two `reasoning.*` blocks, text and a call. The Anthropic body and the OpenAI body hold no block or item whose type starts with `reasoning`. The OpenAI body is the case that changes: today it sends them (`openai/request.rs:162`).
- `another_openrouter_vendor_is_another_destination`: the same message sent to `openrouter:openai/gpt-6-luna` has no `reasoning_details`. Sent to `openrouter:anthropic/claude-haiku-5.5` it has both, unchanged and in order.
- `openai_item_ids_are_not_sent_to_another_destination`: the OpenAI key body for a message of origin `routed("openai")` that holds text with `openai_item_id` has no `id` and no `status` on the message item, and no `id` on the call.
- `a_tool_call_and_its_result_keep_one_id_across_providers` (spec): a foreign assistant message with three calls: ids `tool:0/read+1`, a 70-character id, and `toolu_01A`; the next user message answers all three. For each of the three builders: the first two calls and their results carry `call_` and 16 hex digits; each result's id is its call's; the two new ids differ; neither old id is in the body; `toolu_01A` is unchanged on its call and its result. Sent to its own destination, the same request holds the two old ids unchanged.
- `a_foreign_patch_call_and_its_result_stay_paired_on_the_key_wire`: a foreign `apply_patch` call with an id that does not fit, and its result. The OpenAI key body holds an `apply_patch_call` and an `apply_patch_call_output` with the same new `call_id`.
- `switching_back_sends_the_original_blocks_again` (spec): five messages: user, an assistant turn of origin `anthropic()` with thinking and a signature, user, an assistant turn of origin `openai()` with a reasoning item and item ids, user. The Anthropic body's first assistant message equals that message as stored, signature included, and its second has no reasoning item. The OpenAI body holds the reasoning item and both item ids as stored, and no thinking. The request and its messages are compared before and after the two builds and are equal: the view changed nothing.
- `a_turn_left_empty_by_the_view_is_left_out` (D7): a foreign assistant message of one thinking block. The Anthropic body has one message fewer and no message with empty content. A second case: a foreign assistant message of a reasoning item and one text block whose text is `""`, as the OpenAI reader can store it. It is left out too.
- `empty_foreign_text_is_not_sent` (D6): a foreign assistant message of a text block `""`, a text block `" \n"`, a text block `ok` and a tool call. Each of the three bodies holds the text `ok` and the call, and no empty or blank text part. The same message sent to its own destination goes out as stored, by each builder's own rule.
- `a_message_with_no_origin_is_sent_as_it_is`: the pin's history with `origins` empty, with `origins` all `None`, and with `origins` shorter than the messages: the three bodies are equal for each builder.
- `the_view_is_what_reaches_the_wire`: a local mock server; one request through `AnthropicProvider` whose history holds a foreign reasoning item. The body that arrived has no `reasoning` block.

In `request_pin.rs`:

- `request_bytes_are_unchanged_within_a_destination`: each of the six pinned requests, with every assistant message's origin set to the request's own destination, gives the fixture line byte for byte.
- `request_bytes_are_unchanged_without_a_switch` passes with no change but the new field in its literal. The fixture file is not in this part's diff.

**Verify:** `cargo test -p fusor-provider`.

### Task 6: each turn's own destination

**Change.**

- `Session` gains `origins: Vec<Option<Destination>>`. It is filled as "Who fills `origins`" says: `push_history` (`session.rs:2111`), the reply (`session.rs:1321`), the compaction (`session.rs:1663`), the resumed history (`session.rs:699`). The two requests carry it (`session.rs:1095` and `1548`). Add a `debug_assert_eq!` of the two lengths where the ordinary request is built.
- `rebuild.rs`: `Replay.origins` and `Replay.lead: Option<ModelRef>`; the new arms in `step`; a `ModelTurn`'s origin from the lead's provider and the turn's own model id; `Turn.origins`; `rebuild_requests` passes it; `replace_history` takes the origins.
- `size.rs:26`: `origins: Vec::new()`.
- `CHANGELOG.md`: at OpenRouter, after a change to another upstream vendor, the first vendor's reasoning is no longer sent to the second. Text, tool calls and tool results are sent as before, and a change back sends the first vendor its own reasoning again.

**Tests.** In `crates/fusor-agent/tests/compact.rs`, with the OpenRouter helper of 2b:

- `each_reply_is_filed_under_the_destination_that_produced_it`: turn one on the Anthropic upstream with a tool round, then a change to the OpenAI upstream, then turn two. The last request's `origins` is `None` for each user message, the Anthropic destination for the two replies of turn one, and nothing for a message not yet answered. `rebuild_requests` equals the requests sent.
- `a_change_back_sends_the_first_destinations_turns_as_they_were`: A, then B, then A again over three turns. `openrouter::build_body` of the last request holds the first turn's `reasoning_details` as the fake replied them, and none of the second turn's.
- `a_summary_has_no_origin_and_its_request_carries_the_origins_it_summarises`: a requested compaction after a change. The summary's request has the origins of the messages it holds and `None` last. After it the session's first origin is `None`.

In `crates/fusor-agent/tests/resume.rs`:

- `a_resumed_session_rebuilds_each_turns_destination`: a session with a change, ended, then resumed. The first request after the resume carries the same origins for the old messages as the last request before it did.

In `crates/fusor-agent/tests/rebuild.rs`:

- `a_log_with_no_start_record_gives_no_origins`: a hand-written log of a `HistoryMessage` and a `ModelTurn`. The rebuilt request's origins are all `None`.
- `a_turn_logged_with_no_switch_record_is_filed_under_its_own_vendor`: a hand-written log as a session older than step 1 wrote it. It starts on `openrouter:anthropic/claude-opus-5.5`. Its first `ModelTurn` names `anthropic/claude-opus-5.5`; its second names `openai/gpt-6-luna`, with no `model_switch` between them; a third request follows. The third rebuilt request's origins give the first reply the Anthropic vendor and the second the OpenAI vendor. Built for `openrouter:openai/gpt-6-luna` with `openrouter::build_body`, it holds none of the first reply's `reasoning_details`.

Existing tests: every `assert_eq!(rebuild_requests(..), reqs)` must pass unchanged. They now also compare origins.

**Verify:** `cargo test -p fusor-agent --lib`, `cargo test -p fusor-agent --test compact --test rebuild --test resume`.

### Verifying 2c

The seven commands of 2a and the three of 2b. **Integrator only:** the four of 2b.

### How the reviewer checks 2c

1. Each builder's diff is the one call to the view. What a builder does with an own turn did not change.
2. `view::messages` borrows when no message is foreign. The log and the session's history are never written by it.
3. The fixture file is not in the diff, and `request_bytes_are_unchanged_without_a_switch` changed only by the one field.
4. The view is the table: thinking, redacted thinking and every `Raw` block dropped; empty and blank text dropped; `extra` emptied; ids by D8, on foreign calls and their results only. An own turn's empty text is not touched.
5. The session's `origins` changes in the same four places as `history`, and nowhere else. `replace_history` is the one function that splices both.
6. The replay sets the lead at exactly three records: start, resume, and `ModelSwitch` with `role: Lead`. A sidekick record does not move it. A turn's origin takes the provider from the lead and the vendor from the turn's own model id.
7. Every test file outside the list in the table changed only by `origins: Vec::new()`.
8. Reproduce one claim: keep `Raw` blocks of a foreign turn, and see `openrouter_reasoning_details_are_not_sent_to_anthropic_or_openai` fail. Or apply the id rule to own turns, and see `request_bytes_are_unchanged_within_a_destination` fail on the two odd ids.

---

## Part 2d: the provider at the change, and cost

**Base:** 2c's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-agent/src/session.rs` | `SwitchRequest.provider`; the client check; `Undo.provider`; `switch_model` swaps the client; the undo of an invalid refusal. |
| `crates/fusor-agent/src/live.rs` | `SwitchDrop::NoProvider`; `ModelSwitched.undone` holds the refusal's class. |
| `crates/fusor-agent/tests/compact.rs` | Tests. |
| `crates/fusor-code/src/launch.rs` | `scanned_provider`; the closure; `Launch.providers`; the rig's second provider; tests. |
| `crates/fusor-code/src/headless.rs` | One line: `providers: _` in `drive`'s pattern, which lists every field of `Launch` (`headless.rs:900` to `922`). No behaviour changes. |
| `crates/fusor-code/src/tui_cmd.rs` | Passes `providers` to the chat. |
| `crates/fusor-code/src/stats.rs` | One test. No other change. |
| `crates/fusor-tui/src/lib.rs` | `LeadProviders`; `TuiLaunch.providers`. |
| `crates/fusor-tui/src/app.rs` | The note for `NoProvider`; the undo's note by the refusal's class. |
| `crates/fusor-tui/src/tests.rs`, `src/panel/tests.rs` | The field in the two `TuiLaunch` literals. |
| `crates/fusor-tui/src/commands/tests.rs`, `src/models/tests.rs` | `undone` in the `ModelSwitched` literals: one helper in the first (`switched`, line 80), three literals in the second. One test in the first. |

The chat does not use the clients yet. `Chat::start` binds the new field with `providers: _`, as it binds `fresh_screen` (`lib.rs:564`). 2e moves it into `Controls`.

### Task 7: the session takes a client

**Change,** as in "The provider at the change":

- `SwitchRequest.provider` (`session.rs:347`), `None` in `new` (line 364).
- The client check in `switch_before_request`, after the turn rule.
- `SwitchDrop::NoProvider` (`live.rs:13`). The drop event carries the size and `limit: 0`.
- `Undo.provider` (`session.rs:388`); `switch_model` (line 903) swaps the client; the undo passes the old one back (lines 1273 to 1277).
- The undo of a refusal that strands (D23), as "The trial undoes two kinds of refusal" says: the guard of the arm at `session.rs:1269` to `1272`; `undone: Option<ErrorClass>` in `live.rs:76` and in `switch_model`. The two call sites pass `None` (`session.rs:897`) and the refusal's class (`session.rs:1277`). The doc comment of `Undo` (line 387) says both refusals.
- `app.rs:822` to `826`: the undo's note takes its middle sentence from the class. `ContextOverflow` keeps today's words. `Invalid` gives `model: back to TO. FROM refused the request as invalid.` The other classes D23 names give `FROM refused the key.`, `FROM has no credit.`, `FROM does not offer that model.`, `FROM has reached its spend limit.`, `FROM ended the sign-in.` and `FROM has reached the plan's limit.` Nothing of the provider's message is in the event, so none can be shown.
- `app.rs:853`: the new arm. The note is `model: not changed to REF. No client was built for its provider; choose it again.`

**Write the first test below before the arm is changed, and see it fail**: the run ends `Failed { class: Invalid }`, and the Anthropic fake receives nothing after the refusal.

**Tests,** in `crates/fusor-agent/tests/compact.rs`. Add a price row `openai:gpt-6-luna` to the test table, with rates that differ from the first model's. A helper makes a second `FakeProvider::with_id(ProviderId::OpenAi)`.

- `a_cross_provider_switch_waits_for_the_next_turn` (spec): the lead on the Anthropic fake; a tool round; the change to `openai:gpt-6-luna`, with the OpenAI fake as its client, asked for between the two requests of turn one. The Anthropic fake received two requests and the OpenAI fake none until turn two; then the OpenAI fake receives the third, which names `gpt-6-luna`. The log holds `ModelTurn`, `ModelTurn`, `ModelSwitch` from `anthropic:…` to `openai:gpt-6-luna`, `ModelTurn` with the bare id `gpt-6-luna`. The reply to the second request is in the third request's messages.
- `a_request_in_flight_is_answered_and_billed_on_the_old_model`: in the same run, the second turn's cost in the log is `turn_cost` of the first model's row, and `spend_usd()` is that cost plus the first turn's plus the third's at the OpenAI row.
- `a_change_with_no_client_for_its_provider_is_dropped` (D12): the same change with `provider: None`. No `ModelSwitch` is written, every request goes to the Anthropic fake and names the old model, `waiting()` is `None` afterwards, and the live channel carries `ModelSwitchDropped` with `NoProvider`. No summary was asked for, though `compact_always` was set.
- `a_client_of_another_provider_than_the_models_is_refused`: the change names `openai:gpt-6-luna` and carries the Anthropic fake. Dropped the same way; the Anthropic fake receives no request that names `gpt-6-luna`.
- `a_first_request_refused_as_invalid_goes_back_to_the_old_provider` (D23), written first: the lead on the Anthropic fake; one turn; a change to `openai:gpt-6-luna` with the OpenAI fake as its client; the OpenAI fake answers its first request with an error of class `Invalid` and status 400. Then: the Anthropic fake receives the next request, which names the old model and holds the same messages as the refused one; the run goes on and ends its turn; the log holds two `ModelSwitch` records, there and back, with a `ProviderError` of class `Invalid` that names `openai:gpt-6-luna` between them; the live channel carries `ModelSwitched` with `undone: Some(Invalid)`; `waiting()` is `None`. A resumed session rebuilds the same history.
- `an_invalid_refusal_inside_the_destination_ends_the_run_as_before`: a change from the first Anthropic model to the second; the fake refuses the first request after it as `Invalid` with status 400. The outcome is `Failed { class: Invalid }` and the log holds one `ModelSwitch`.
- `a_refusal_the_program_made_is_not_undone`: the change to `openai:gpt-6-luna` again; the OpenAI fake's error is `Invalid` with no status, as the secret scan's is. The outcome is `Failed { class: Invalid }`, the log holds one `ModelSwitch`, and the Anthropic fake receives nothing more.
- `a_second_invalid_refusal_ends_the_run`: as the first test, but the Anthropic fake refuses the resend as `Invalid` too. The outcome is `Failed { class: Invalid }` and the log holds exactly two `ModelSwitch` records: the session does not go back and forth.
- `a_first_request_refused_for_size_goes_back_to_the_old_provider` (D15): the OpenAI fake answers its first request with `ContextOverflow`, and the error carries a usage. The resend goes to the Anthropic fake and names the old model. The log holds two `ModelSwitch` records, there and back. The failed attempt's `ProviderError` names `openai:gpt-6-luna`. The live event's `undone` is `Some(ContextOverflow)`. Spend, after the run: `spend_usd()` holds `turn_cost` of the OpenAI row for the refused attempt's usage, beside the turns' costs at the Anthropic row; a resumed session's `spend_usd()` is equal; and the sum of `fusor_agent::billed_costs` over the log is equal.
- `spend_restored_on_resume_equals_live_spend_after_a_cross_provider_switch`: after the run of the first test, a resumed session's `spend_usd()` equals the ended session's.
- `a_change_back_to_the_first_provider_uses_the_client_it_is_given`: A, then OpenAI, then A again with the Anthropic fake as the client. The last request reaches the Anthropic fake.

In `crates/fusor-tui/src/commands/tests.rs`:

- `an_undo_says_which_refusal_it_was`: the `ModelSwitched` event with `undone: Some(ContextOverflow)` writes today's note. With `Some(Invalid)` it writes `model: back to TO. FROM refused the request as invalid.` Both put the old model back on the status line, as `the_status_line_goes_back_when_a_change_is_undone` (line 680) holds.

Existing tests: no assertion changes. No existing request carries a client, and each stays at its session's provider. The `undone` field changes type, so its literals change by that and nothing else: `undone: false` becomes `None` and `undone: true` becomes `Some(ErrorClass::ContextOverflow)` in `compact.rs` (lines 475, 1193 and 1299) and in the two chat test files of the table.

**Verify:** `cargo test -p fusor-agent --test compact --test resume`, `cargo test -p fusor-tui --lib commands::`.

### Task 8: launch builds the client

**Change,** in `crates/fusor-code/src/launch.rs`:

- `scanned_provider`, as in "The provider at the change". It refuses `Local` before it looks for a key: `key_var` has no variable for it (`headless.rs:246`), so the key sentence would be wrong there. Launch's loop (lines 525 to 536) calls it and prints its error as today: `fusor: ` and the text, exit code `USAGE`. The earlier key check (lines 481 to 487) stays where it is and takes its text from the same place, so a launch with no key stops before the prompt is read, as today.
- `Launch.providers: fusor_tui::LeadProviders`. `drive` in `headless.rs` names every field of `Launch` with no `..`, so it gains `providers: _`. `keyed` is `keys.available()` (`headless.rs:268`). `build` is the closure. It is made after delegation has taken its copy of the map (`launch.rs:615`).
- The terminal rig (`launch.rs:472` to `480`): when `FUSOR_FAKE_PROVIDER_OPENAI` is set, the closure returns for OpenAI a scripted `FakeProvider` with the id `OpenAi`, inside the scan, and `keyed` holds OpenAI. `scripted_provider` (line 907) gains the id as a parameter. Without that variable the rig's closure refuses every provider but the lead's.
- `tui_cmd.rs:237`: `providers: launch.providers`.
- `fusor-tui/src/lib.rs`: `LeadProviders`, exported; `TuiLaunch.providers`. The chat tests' helper (`tests.rs:137`) and the panel's (`panel/tests.rs:650`) pass an empty `keyed` and a closure that refuses with launch's sentence for the provider asked for, written out in the helper.

**Tests,** in the test module of `launch.rs` (line 989), on its `Fixture`. They build a git repository, so the integrator runs them.

- `a_provider_built_at_the_switch_scans_its_requests_for_secrets` (spec): the process has keys for Anthropic and OpenAI and one more variable, `DEPLOY_TOKEN`, with a long value. An interactive launch on an Anthropic model. `(launch.providers.build)(ProviderId::OpenAi)` returns a client. A request whose user text holds that value fails with `ErrorClass::Invalid` and a message that starts `the request was not sent` and names `DEPLOY_TOKEN`. User settings point `providers.openai.baseUrl` at a local mock server: it received nothing.
- `a_provider_built_at_the_switch_uses_the_users_base_url_and_key`: the same launch; a clean request through the built client reaches the mock server at `/v1/responses` with `authorization: Bearer` and the test key.
- `a_provider_built_at_the_switch_keeps_zero_retention` (spec: "the same secret-scanning wrapper, base URL and zero-retention setting"): the process has keys for Anthropic and OpenRouter. User settings set `providers.openrouter.zdr` to `true` and `providers.openrouter.baseUrl` to a local mock server. An interactive launch on an Anthropic model, so launch itself builds no OpenRouter client. One request through `(launch.providers.build)(ProviderId::OpenRouter)`: the body that arrived has `provider.zdr` `true` and `provider.data_collection` `deny`. A second launch with the setting absent sends `provider.zdr` `false`. Until now no test in `fusor-code` held this setting, so a closure that passed `false` would have passed every test.
- `a_provider_with_no_key_is_not_built_and_says_what_to_set`: with no OpenAI key, `build` returns `Err` whose text is ``set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup` ``, and `keyed` holds Anthropic only.
- `the_leads_own_provider_is_launchs_client_and_is_built_once`: `build` for Anthropic returns the client `launch.deps.provider` holds (`Arc::ptr_eq`). Two calls for OpenAI return the same client.
- `a_local_provider_is_refused`: `build(ProviderId::Local)` is `Err` with `provider local is not available yet`.

No test sends a request to a provider's real endpoint. That a repository's file cannot set the base URL is held by the settings code and its own test (`settings.rs:644`; `provider_base_url_getter_checks_the_source_scope`, `settings.rs:1630`). That it cannot set zero retention is held the same way (`openrouter_zdr_only_from_fusor_user_settings`, `crates/fusor-config/tests/settings.rs:714`). The reviewer checks that `scanned_provider` reads the URL and the zero-retention switch through those two getters and from nowhere else.

Existing tests: `both_launches_parse_the_models_and_refuse_an_unbuilt_provider` (line 1836) and `print_launch_is_unchanged` (line 1962) must pass unchanged.

**Verify:** `cargo build -p fusor-code --tests`; the tests are the integrator's.

### Task 9: cost across providers

**Change.** None outside tests.

**Test,** in the test module of `crates/fusor-code/src/stats.rs` (line 965):

- `a_turn_after_a_cross_provider_switch_is_keyed_at_the_new_provider` (spec). A real session, not hand-written records. A store in a temporary directory, as `unlistable_sessions_make_wasted_spend_unknown` makes one (line 1125). `SessionDeps` built by hand with a `FakeProvider`, the bundled price table and no inbox, as `crates/fusor-agent/tests/compact.rs:222` to `252` builds one. The steps: a session on `anthropic:claude-opus-5-5` runs one turn and ends; it is reopened and resumed; before `run`, a change to `openai:gpt-6-luna` is asked for with a second fake as its client; `run` sends its one request, which is a turn's start, to the second fake. Then `Summary::from_session`:
  - `models` has exactly the keys `anthropic:claude-opus-5-5` and `openai:gpt-6-luna`;
  - each tally's cost is `turn_cost` of its own row for the usage the fake reported;
  - `providers()` has the two subtotals;
  - `total.cost_usd` is their sum, and equals the sum of `fusor_agent::billed_costs` over the log;
  - no key is `anthropic:gpt-6-luna`.

`a_turn_after_a_lead_model_switch_is_keyed_at_its_provider` (line 976) stays as it is.

**Verify:** `cargo test -p fusor-code --lib stats::`.

### Verifying 2d

The seven commands of 2a, the three of 2b, and:

```sh
cargo build -p fusor-code --tests
cargo test -p fusor-code --lib stats::
```

**Integrator only:** the four of 2b. `cargo test -p fusor-code` holds this part's launch tests.

### How the reviewer checks 2d

1. A client is built in one function. Launch's loop and the closure both call it. It reads the base URL and the zero-retention switch through `settings.base_url` and `settings.openrouter_zdr` and from nowhere else. Outside tests, nothing in `fusor-code` constructs a provider client but `build_provider`.
2. Every client the closure returns is inside `ScanningProvider`.
3. The closure's map is its own copy. The supervisor's map is copied before the closure is made and is not written after.
4. The session uses a given client only when its `id()` is the model's provider, and keeps its own only when the model is at the session's provider. Every other case drops the change.
5. The check comes before the size check, so a change that cannot apply asks for no summary.
6. `Undo` holds the old client, and the undo's request passes it back.
7. The undo fires for exactly two kinds of refusal: `ContextOverflow` with a trial held, as before; and a class the session does not retry with an HTTP status of 400 or more, a trial held, and the trial's model at another destination than the model in use (D23, extended after the 2d review). It fires once: the trial is taken before `switch_model` runs. No text of the provider's message is in `LiveEvent::ModelSwitched` or in the chat's note.
8. Reproduce the new claim: take the `Invalid` case out of the guard, and see `a_first_request_refused_as_invalid_goes_back_to_the_old_provider` fail with `Failed { class: Invalid }`. Then drop the status test, and see `a_refusal_the_program_made_is_not_undone` fail. Reduce the classes to `Invalid` alone, and see `a_first_request_refused_for_the_key_goes_back_to_the_old_provider` fail with `Paused { class: Auth }`. Accept any status, and see `an_invalid_answer_with_a_success_status_is_not_undone` fail.
9. `a_provider_built_at_the_switch_keeps_zero_retention` fails when the closure passes `false` for `zdr`.
10. `stats.rs` changed only in its test module.
11. The chat still refuses another provider (`commands.rs:219`): nothing can ask for a cross-provider change yet. A change of OpenRouter vendor can already be undone for a refusal D23 names.
12. Reproduce one claim: let `switch_model` keep the session's client always, and see `a_cross_provider_switch_waits_for_the_next_turn` fail because the third request reaches the Anthropic fake.
13. The integrator's run of `cargo test -p fusor-code` is green.

---

## Part 2e: Select lead and the warning across destinations

**Base:** 2d's merge commit.

### What the review of 2d leaves to 2e

- The builder (`LeadProviders::build`) fails with one of two sentences: the missing-key sentence (`set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup``) or the client's own build error. For either, the chat shows `not switched: {e}` and leaves the picker open. Nothing reaches the session's handle.
- The client in a `SwitchRequest` is the builder's result and nothing else, and it is attached for every change, inside the provider too. The session installs any client whose id is the model's provider and cannot tell a scanned client from a bare one, so the builder is the only source (`SwitchRequest.provider`'s doc comment).
- `LeadProviders.keyed` is for display only: the `no key` row and whether a group opens. Whether a change can be made is the builder's answer, never `keyed`'s.
- The undo's notes gain their third part, ` This conversation is sent to Anthropic again.`, for every class D23 names.
- The notes must read sensibly for this sequence, which 2d pins in `a_change_that_waited_through_an_undo_takes_the_resend` and `a_second_refusal_after_a_waiting_change_ends_at_the_first_provider`: the lead is at Anthropic; a change to OpenAI applies; while its first request is in flight the person chooses an OpenRouter model; OpenAI refuses and the change is undone; the resend starts the same turn, so the waiting change applies and the same request goes to OpenRouter; if OpenRouter refuses too, that change is undone and the request is answered at Anthropic. The chat then shows `now`, `back to`, `now` and perhaps `back to` again within one request. Each hop is one the person asked for or its undo.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/commands.rs` | `Controls.providers`; `usable`; `change_model` and `request_change`; `/status`; the help text. |
| `crates/fusor-tui/src/lib.rs` | `Chat::start` puts `providers` in `Controls`, and writes the note at a resume. |
| `crates/fusor-tui/src/models.rs` | The groups; the superseded rule for each of them; the `no key` row; the detail line; the warning's `Sent to` row. |
| `crates/fusor-tui/src/app.rs` | The notes when a change takes effect and when it is undone. |
| `crates/fusor-tui/src/resume.rs` | `moved_note`. |
| `crates/fusor-tui/src/models/tests.rs`, `src/commands/tests.rs`, `src/resume/tests.rs` | Tests. |
| `crates/fusor-tui/tests/terminal.rs` | One rig test. |
| `CHANGELOG.md`, `README.md` | One entry; one line. |

### Task 10: the list

**Change,** in `models.rs`:

- `Controls` gains `providers: LeadProviders`, and `usable(&self, p: ProviderId) -> bool`: `p` is the provider of the model on screen, or `providers.keyed` holds it.
- `groups(prices, lead, waiting)` keeps its three arguments and gives a group for each provider (D17). For each of Anthropic, OpenAI and OpenRouter, in that order: every names-table id at that provider in the table's order, then every other priced id at it, sorted. A provider with no priced model gives no group. A names-table id with no price row is still listed, with `no price`, in a group that has a priced model.
- The lead no longer chooses the group or the vendor: the test `here` (lines 143 to 144) loses its vendor half. The lead and the waiting change are read for one thing only, the superseded rule (D24). `shown` (lines 138 to 142) becomes a test of a provider and an id: the pair is not in `SUPERSEDED`, or the lead is that id at that provider, or the waiting change is. Today's `shown` compares the lead's id alone, because its one group is the lead's provider; with three groups it must compare the provider too, or a lead at OpenAI whose id matched an Anthropic entry would bring that row back.
- `listed`, `visible_groups`, `Facts::new` and `position` keep the signatures pull request 177 gave them. `render` still reads the waiting change once for the draw (`models.rs:1173` to `1177`).
- A row can still go while the picker is open, but only a superseded one, when it stops being in use or waiting. `position` then lands on the model in use, as today. A change of vendor no longer removes a row. The doc comment of `position` (lines 294 to 296) loses its first case.
- A group whose provider is not usable is one row (D18). `Picker::folded` (line 256) is true for it always, a filter or not. The row is ` ▸ NAME (N models)`, dim as a whole, with `no key` right-aligned to the width. `N` counts the models the group lists, so a superseded model that is not shown is not counted. Under a filter `N` counts the listed models that match, and the row stays while one matches.
- On that row Left, Right and Enter do nothing, and the footer has no enter hint. The detail line is `NAME · no key · ` and the closure's refusal: ``OpenRouter · no key · set OPENROUTER_API_KEY to an OpenRouter API key, or run `fusor setup` ``. The closure builds nothing for a provider with no key, so this makes no client.
- `expanded_height` (line 177) counts a usable group as its row and its models, and any other group as one row.
- The detail line of a model row (lines 533 to 538) ends `sent to WHERE, as now` when the row's destination is the lead's, else `sent to WHERE, from the next turn`. `WHERE` is `sent_to`.

The roomy screen at 100 columns by 30 rows, with the bundled price table, keys for Anthropic and OpenAI, the lead on Opus 5.5, just opened. It is 17 rows. The bundled table prices Fable 5.1, and the list leaves it out:

```
Select lead
Enter uses your pick for this session only.

  ▾ Anthropic
    1. Fable 5.2         Most capable                                            $8 in / $40 out
❯   2. Opus 5.5 ✓        For long coding work                                    $4 in / $20 out
    3. Sonnet 5.5        Routine work, lower price                               $2 in / $10 out
    4. Haiku 5.5         Fast and cheap                                     $0.10 in / $0.50 out

  ▾ OpenAI
    5. GPT-6 Luna        Fast and affordable                                $0.10 in / $0.50 out

  ▸ OpenRouter (3 models)                                                                 no key

claude-opus-5-5 · 1,000k window · sent to Anthropic, as now

↑↓ move · ←→ fold · 1-9 jump · / filter · enter use this session · esc close
```

The rates are the bundled table's; the test reads them from the table. With Fable 5.1 in use or waiting, its row comes back as row 2, the rows below it move down one, and the screen is 18 rows.

**Tests,** in `models/tests.rs`. A helper `wide_launch(e, keyed)`: the bundled price table, the lead `anthropic:claude-opus-5-5`, and `providers` with the given keyed set and a closure that returns a `FakeProvider` with the asked id for a keyed provider and launch's refusal text for any other.

- `select_lead_lists_every_provider_with_a_priced_model`: keyed Anthropic and OpenAI. The area's 17 rows equal the screen above, row for row. The OpenRouter row is dim. `picker_rows` is 17.
- `a_provider_with_no_priced_model_is_not_listed` (D17): on `picker_prices()` (line 953), which holds Anthropic rows only, the list is one group and the roomy screen is the 12 rows `the_picker_shows_every_row_at_30_rows_by_100_columns` (line 998) already compares.
- `a_superseded_model_is_listed_only_where_it_is_in_use_or_waits` (D24), on the bundled table with every provider keyed. With the lead on Opus 5.5 and nothing waiting, no group holds `claude-fable-5-1`. With the lead `anthropic:claude-fable-5-1`, the Anthropic group holds it second and `picker_rows` is one more. With the lead `openai:gpt-6-luna` and a change to `anthropic:claude-fable-5-1` waiting, the Anthropic group holds it, with `→`. With the lead `openai:claude-fable-5-1`, a made-up id given a price row for the test, the OpenAI group holds that row, because no entry names OpenAI, and the Anthropic group still leaves its own out.
- `a_superseded_row_goes_when_the_lead_moves_to_another_provider`: the picker open on the lead `anthropic:claude-fable-5-1`, the cursor on its row. A `ModelSwitched` event to `openai:gpt-6-luna` through `c.on_live`. The Fable 5.1 row is gone, the cursor is on GPT-6 Luna with `✓`, and the area is one row shorter.
- `a_provider_with_no_key_counts_only_the_models_it_lists`: the lead at OpenAI, no Anthropic key. The row is `▸ Anthropic (4 models)` with `no key`: the bundled table prices five Anthropic models and one is superseded.
- `a_provider_with_no_key_does_not_open_and_says_what_to_set`: Down to the OpenRouter row. The detail line is the `no key` line above. The footer is `↑↓ move · ←→ fold · 1-9 jump · / filter · esc close`. Enter, Right and Left change nothing on the screen, and nothing waits.
- `a_filter_does_not_open_a_provider_with_no_key`: `/luna` leaves `▾ OpenAI` with its one row and `▸ OpenRouter (1 model)` with `no key`; the title's right is `1 match`.
- `with_a_key_openrouter_lists_every_vendor`: keyed OpenRouter too. The group holds Opus 5.5, GPT-6 Luna and Haiku 5.5, numbered 6 to 8. The detail line of its GPT-6 Luna row is `openai/gpt-6-luna · 1,050k window · sent to OpenAI through OpenRouter, from the next turn`.
- `a_row_at_another_provider_says_where_it_is_sent`: the detail line of the direct GPT-6 Luna row ends `sent to OpenAI, from the next turn`; of the Sonnet 5.5 row, `sent to Anthropic, as now`.
- `the_list_does_not_change_when_the_lead_moves`: with the picker open on the lead Opus 5.5, a `ModelSwitched` event to `openai:gpt-6-luna` through `c.on_live`. The rows are the same; `✓` is on GPT-6 Luna; the detail lines swap their endings; the area's height is the same.
- `numbers_run_through_open_providers_and_stop_at_nine` (line 1153) must pass unchanged.
- The tests pull request 177 added (`models/tests.rs:3744` on) must pass unchanged: they run on `picker_prices()`, which gives one group. They hold the rule inside a group, the cursor when a superseded row goes, and the filter.

Existing tests that change, all in `models/tests.rs`, because the lead no longer chooses the group or the vendor, and because a `local:` model is not listed (D21):

| Test | Line | Change |
| --- | --- | --- |
| `at_openrouter_the_picker_lists_only_the_leads_vendor` | 1054 | Removed. `with_a_key_openrouter_lists_every_vendor` and the 2a test `an_openrouter_id_with_no_slash_has_the_empty_vendor` take its place. Keep its second half, the lead `openrouter:plain`, as `a_lead_with_no_vendor_says_sent_to_openrouter`. |
| `a_bare_price_key_with_a_colon_is_listed` | 1808 | Its table gains the key `openai:gpt-x`, which is now a group of one. The first half still reads group 0, Anthropic's, and does not change. In the second half the screen gains a blank row and `▸ OpenAI (1 model)` with `no key` under the Anthropic rows; the list is then 16 rows, so the test draws at 16 rows, not 14, to keep the roomy layout; the asserted row 8 does not move. |
| `a_single_spare_row_above_goes_to_the_picker` | 467 | It puts the lead on `local:one` with four `local:` price rows to get a list of a known height. A `local:` model is no longer listed. Use the lead `openai:one` and four `openai:` rows; the heights it asserts do not change. |
| `a_provider_with_one_model_says_1_model` | 1833 | The same: the lead `openai:one` and one `openai:` row. The rows it asserts become `❯ ▸ OpenAI (1 model)` and `OpenAI · 1 model`. |
| `the_detail_forms_fit_96_columns_for_the_longest_bundled_id` | 1368 | Its launch has the bundled table and the lead at OpenRouter, so two `no key` rows now stand above the OpenRouter group. Row indexes move; the detail texts do not. |
| `a_detail_line_that_cannot_fit_is_cut_with_an_ellipsis` | 1402 | The same. |
| `a_change_of_vendor_under_the_open_picker_re_makes_the_list_and_the_area` | 1849 | Removed: a change of vendor no longer changes the list or its height. `the_list_does_not_change_when_the_lead_moves` takes its place, and also asserts the area's height is the same before and after. |

The helpers `uncut` and `uncut_with` (line 2469) call `visible_groups` and `Facts::new` with the signatures they have; they do not change.

Search the file for `routed_launch`, `groups(`, `Local` and `OpenRouter` for any other. Change only what the new list forces, and say which in the hand-back.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Task 11: the warning's rows

**Change,** in `models.rs`: the `Sent to` row (lines 1032 to 1037) is `WHERE, as now` when the target's destination is the lead's, else `WHERE as well, from the next turn` (D20). The `When` row is 2b's.

The warning for a change from Opus 5.5 to GPT-6 Luna, at 80 columns. The figures are examples:

```
Change the lead to GPT-6 Luna?
GPT-6 Luna may have no cache here: its first request may re-read everything.

  History    100,000 tokens at $0.125 per million (30m cache write)
  Estimate   up to about $0.01 to re-read this history, then cached reads
  When       at the start of the next turn
  Sent to    OpenAI as well, from the next turn
  Kept       for this session only

enter change · c compact first, then change · esc keep Opus 5.5
```

**Tests:**

- `the_warning_names_a_new_destination`: the row function, lead `anthropic:claude-opus-5-5`. Target `openai:gpt-6-luna`: `  Sent to    OpenAI as well, from the next turn`. Target `openrouter:openai/gpt-6-luna`: `  Sent to    OpenAI through OpenRouter as well, from the next turn`. Target `anthropic:claude-sonnet-5-5`: `  Sent to    Anthropic, as now`. Each form fits 80 columns in 10 rows.
- `the_warning_fits_10_rows_and_80_columns` (line 2643) changes in one place: the expected row for the other vendor is `  Sent to    OpenAI through OpenRouter as well, from the next turn`, and the assertion that no row holds `as well` is kept for the same-vendor case only. The reason: step 1 left the wording for step 2 (the 1c plan, correction 9).

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Task 12: asking, and the change

**Change.**

- `Chat::start` (`lib.rs:688`) puts `providers` in `Controls`.
- `change_model` (`commands.rs:215`) becomes, in this order:
  1. the model on screen: `request_change`, as today (it cancels a waiting change);
  2. the model's provider is `Local`: the notice is `not switched: provider local is not available yet`, and nothing else happens. The words are `MissingProvider`'s (`fusor-provider/src/providers.rs:20`), which launch prints too. This comes before the price check, as launch checks the provider before the price; without it a `local:` model with no price row would get a price error;
  3. no price row: `request_change`, as today (the session refuses and the notice says so);
  4. the model is at another provider than the model on screen: call `(ctl.providers.build)(next.provider)`. On `Err(why)` the notice is `not switched: ` and `why`, and nothing else happens: nothing waits, nothing is replaced, the picker stays open;
  5. the change crosses (`Destination::of` of the two models differs, as 2b's `change_time` compares them), or the session has answered a request and the size is 20,000 or more: open the warning;
  6. else `request_change`.

  The refusal of another provider (lines 219 to 226) is gone.
- `request_change` (`commands.rs:245`): when the model is at another provider than the model on screen, it calls `build` again, which returns the client made in step 4, and sets `SwitchRequest.provider`. On `Err` it writes the same notice and asks for nothing. A change inside the provider carries no client, as today.
- The notes of "What the person is told": the two at the answer (`commands.rs:274` to `283`), the one when a change takes effect and the one after an undo (`app.rs:822` to `844`). The undo's note gains its third part, ` This conversation is sent to WHERE again.`, when the two models' destinations differ; `WHERE` is `sent_to` of the model gone back to. `/status` (`commands.rs:419`) adds `code will go to: ` and `(ctl.text.destinations)(&next, ctl.sidekick.as_ref())` after `code goes to:` when a waiting change crosses.
- `COMMANDS` (`commands.rs:57` to `60`): `/model` is `[name] choose the lead's model from a list, or switch to NAME: at once inside its provider, from the next turn at another`.
- `CHANGELOG.md`: `/model` can now move the lead to a model at another provider, or at another upstream vendor at OpenRouter, when a key and a price are there. The list shows every provider; one with no key is dimmed with `no key`. Such a change always asks first, whatever the size of the conversation, and names where the conversation will be sent. It takes effect at the start of the next turn. The new provider is sent the text, tool calls and tool results of the conversation, not the first provider's reasoning. `/status` shows where code goes now and where it will go.
- `README.md:116`: the `/model` row says the lead can move to any model with a key and a price.

**Tests,** in `models/tests.rs` unless said, on `wide_launch`.

- `a_new_destination_is_named_before_the_answer_at_any_size` (spec): before any request, `/model openai:gpt-6-luna`. The warning is open. Its rows hold `  When       at the start of the next turn` and `  Sent to    OpenAI as well, from the next turn`. Nothing waits and the fakes received nothing. After a pause and Enter: the change waits, the note is the one in the table, and once it takes effect the record has `confirmed` true. The same after a turn that reports 100 tokens. The same for `openrouter:openai/gpt-6-luna` from the lead `openrouter:anthropic/claude-opus-5.5`.
- `a_change_inside_the_destination_is_still_not_asked_about_under_20000_tokens`: `/model claude-sonnet-5-5` in the same chats opens no warning. `a_short_history_switches_without_asking` must pass unchanged.
- `an_enter_typed_with_the_command_does_not_confirm_a_new_destination`: the line `/model openai:gpt-6-luna` and its Enter, then a second Enter with no pause. The warning is still open and nothing waits. (The rule is step 1's, `models.rs:306` to `310`; this holds it for the warning that is never skipped.)
- `esc_on_a_new_destination_changes_nothing`: nothing waits, no note, and the OpenAI fake was never built into a request.
- `enter_on_another_providers_row_asks_and_then_waits_for_the_next_turn`: in the picker, Down to GPT-6 Luna, Enter: the warning opens over the picker. Pause, Enter: both close, the status line holds `Opus 5.5 (GPT-6 Luna next turn)`. After the next message the Anthropic fake has received nothing new and the OpenAI fake has received one request that names `gpt-6-luna` and carries the conversation so far.
- `a_client_that_cannot_be_built_refuses_the_change` (spec section 3, "the switch is refused and nothing changes"): `/model openrouter:openai/gpt-6-luna` with no OpenRouter key. The notice is ``not switched: set OPENROUTER_API_KEY to an OpenRouter API key, or run `fusor setup` ``. No warning opened, nothing waits, and a change that was already waiting still waits.
- `a_local_model_is_refused_with_launchs_words` (D21): `/model local:anything`, with no price row for it, gives `not switched: provider local is not available yet`. The same with a price row. Nothing waits and no warning opens.
- `the_chat_says_where_the_conversation_is_sent_when_the_change_takes_effect`: the `ModelSwitched` event to `openai:gpt-6-luna` writes `model: now openai:gpt-6-luna. This conversation is now sent to OpenAI.` An event inside the provider writes `model: now …` alone, as today. An undo from `openai:gpt-6-luna` back to `anthropic:claude-opus-5-5` ends ` This conversation is sent to Anthropic again.`, for `undone: Some(ContextOverflow)` and for `Some(Invalid)`. An undo inside the provider has no such sentence. No note holds `Nothing more is sent`.
- `a_change_dropped_for_want_of_a_client_says_so`: the `ModelSwitchDropped` event with `NoProvider` writes the note of Task 7 and the status line goes back.

In `commands/tests.rs`:

- `status_says_where_code_goes_now_and_from_the_next_turn`: with the change waiting, `/status` holds `next: openai:gpt-6-luna, from the next turn`, `code goes to: anthropic (lead claude-opus-5-5)` and `code will go to: openai (lead gpt-6-luna)`, in the form the test's `destinations` stand-in gives (`tests.rs:171`). With a change inside the provider waiting, there is no `code will go to` line.
- `choosing_the_model_in_use_cancels_a_waiting_change_of_destination`.

An existing test in `commands/tests.rs` changes: `unpriced_model_is_refused` (lines 858 to 888). Its second half types `/model openai:gpt-6-luna` and expects a notice that holds `provider`, with the comment that another provider's model is refused even with a price. That refusal is gone. Two changes:

- The price it adds is under the bare key `gpt-6-luna`, which prices nothing at OpenAI: a bare key is Anthropic's (`lookup_ref`, `fusor-provider/src/pricing.rs:436` to `442`). Add it under `openai:gpt-6-luna`, so the model has a price and the test reaches the key check.
- The expected notice is ``not switched: set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup` ``, from the helper's closure (2d, Task 8). The comment says: another provider's model with a price is refused when there is no key for it. The rest of the test, that the lead stays on its model, does not change.

Existing tests that change, in `models/tests.rs`: two places send `/model openrouter:openai/gpt-6-luna` from an Anthropic-upstream lead and expect it to wait at once (line 1097, in the test Task 10 removes; and line 1859, also removed). If any other test types a change of vendor, it now meets the warning: add a pause and Enter, and say which in the hand-back.

In `tests/terminal.rs`, for the integrator: `the_lead_moves_to_another_provider_on_a_real_terminal`. Start the rig through `Rig::launch` (line 1846) with the extra variable `FUSOR_FAKE_PROVIDER_OPENAI` naming a second script of one text reply, `from luna`. Send a message and wait for `ready (`. Send `/model openai:gpt-6-luna` and Enter; `see("Change the lead to GPT-6 Luna?")`; the screen holds `OpenAI as well, from the next turn`. Wait more than a second; send Enter; `see("from the next turn")`; the status line holds `next turn`. Send a second message; `see("from luna")` and `see("This conversation is now sent to OpenAI.")`. The screen with its history holds no `Change the lead to` and no `Select lead`.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Task 13: the note at a resume

A resume still starts on the session's first model (correction 15). When the session had moved its lead, that sends the conversation back to another destination, with turns the first provider did not produce, as an uncached re-read with no estimate. Nothing says so today: the interactive launch prints no `sending code to` line (`launch.rs:543` is print mode only). And the warning that moved the lead said `Kept for this session only`, yet a resume of that same session goes back. Step 4 fixes the resume. Until then the chat says what happened.

**Change.**

- `crates/fusor-tui/src/resume.rs`: `pub fn moved_note(records: &[LogRecord], model: &ModelRef) -> Option<String>`. The model the lead was last on is the one named by the last of these records: `SessionStarted`, `SessionResumed`, and `ModelSwitch` with `role: Lead`. They are the three the replay reads (2c). When there is none, or when `Destination::of` of that model equals `Destination::of(model)`, it returns `None`. Else the note is `this session was last on LAST. It resumes on MODEL, so this conversation is now sent to WHERE. The first request there may re-read the whole conversation.` `LAST` and `MODEL` are full references; `WHERE` is `sent_to` of the resumed model's destination, which `models.rs` makes `pub(crate)`.
- `crates/fusor-tui/src/lib.rs`: in the resume block, after the `resumed session … · the lead has its full history` note (lines 662 to 665), write `moved_note(&log, &model)` when it is `Some`. The log was read before the session is reopened (line 621), so this resume's own record is not in it yet. `model` is the launch's model (line 604).
- It is one note, written once. A later resume of the same session finds this resume's `SessionResumed` record last, on the same model, and says nothing.

**Tests,** in `crates/fusor-tui/src/resume/tests.rs`:

- `a_resume_on_another_destination_than_the_last_says_so`: hand-written records. A start on `anthropic:claude-opus-5-5` and a lead `model_switch` to `openai:gpt-6-luna`, resumed on the first model: the note of the table in "What the person is told", word for word. A start on `openrouter:anthropic/claude-opus-5.5` and a switch to `openrouter:openai/gpt-6-luna`, resumed on the first: the note ends its second sentence `sent to Anthropic through OpenRouter.`
- `a_resume_where_the_session_left_off_says_nothing`: `None` for a log with no switch; for a switch inside the destination, Opus 5.5 to Sonnet 5.5; for a switch there and back; for a switch away followed by a `SessionResumed` on the first model, which is the second resume; for a sidekick's `model_switch` record; and for a log with no start record.
- `resume_says_when_the_conversation_goes_back_to_another_destination`: in the chat, as `resume_shows_the_changed_working_directory` (line 253) is built: a session of one exchange, with a lead `model_switch` record to `openai:gpt-6-luna` appended to its log, then resumed. The screen holds the note once, below the `resumed session` note. A session with no such record resumes with no such note.

**Verify:** `cargo test -p fusor-tui --lib resume::`.

### Verifying 2e

The seven commands of 2a, `cargo test -p fusor-tui --lib commands::` and `cargo test -p fusor-tui --lib resume::`. **Integrator only:** the four of 2b. The terminal rig holds this part's one new test.

### How the reviewer checks 2e

1. `request_change` is still the only place that builds a `SwitchRequest`, and it sets a client only for a model at another provider than the model on screen.
2. The order in `change_model` is the six steps. The `Local` refusal comes before the price check. A client that cannot be built stops before the warning and before the session's handle is touched.
3. The skip rule is one expression: crosses, or answered and 20,000 or more. No path to another destination goes round the warning.
4. The warning for a new destination is answered only after the pause, like any warning. No new key answers it.
5. The picker holds a cursor, the folds and the filter. `no key`, `✓`, `→`, the detail line's ending and the warning's two rows are worked out at each draw, from one read of the waiting change.
6. A provider with no key never opens, with or without a filter, and its detail line makes no client.
7. The 17-row test compares every row exactly. The 12-row test of step 1 passes unchanged, and so does every test pull request 177 added.
8. The superseded rule is one test of a provider and an id, used for every group. `SUPERSEDED` is not changed. A superseded row is shown only for the lead or the waiting change at that same provider, and a `no key` row does not count a model it does not list.
9. Each of the seven lines of "What the person is told" is asserted by a test named in this part or in 2b. The undo's note speaks of the lead's conversation only: no note says that nothing more is sent to a provider.
10. `moved_note` reads the same three records as the replay, compares destinations and not models, and is written once, after the `resumed session` note. It reads the log before this resume's record is appended.
11. Reproduce one claim: drop `crosses` from the skip rule, and see `a_new_destination_is_named_before_the_answer_at_any_size` fail before any request.
12. All eleven of the spec's step 2 tests exist by name: one in 2a, one in 2b, five in 2c, three in 2d, one in 2e.
13. The integrator's run of the terminal rig is green.

### Changed by the review of 2e

The independent review of 2e found one major and six minors. Its fixes change what the sections above say in these places:

- **The short form of the warning keeps `Sent to`.** For a target at another destination the `Sent to` row is the last row dropped: it stays in the area under the title, ahead of History, Estimate and the pointer. Where the area cannot show the title, `Sent to` and the answer row together, Enter and `c` are not taken, the answer row reads `window too small to confirm · esc keep NAME`, and Esc and Ctrl+C still decline. `Warning.drawn` means drawn with that row visible. A warning inside the destination is as it was at every size.
- **Consent is enforced twice.** The chat asks when the person chooses (`change_model`). The session checks again when it applies (`switch_before_request`): a waiting change whose destination is not that of the model in use, and whose request is not `confirmed`, is dropped with `SwitchDrop::Unconfirmed`, and the chat says `model: not changed to REF. The model in use changed after you chose it, so it would now send this conversation somewhere you were not asked about. Choose NAME again to be asked.` `confirmed` keeps its meaning: a person answered a warning for this target with Enter or `c`. A change inside the destination applies without it, as before. The session's own undo is not a request and is not checked. The case this closes: on Opus, GPT-6 Luna is confirmed; while its first request is held, another OpenAI model is chosen, which needs no warning; OpenAI refuses, the undo goes back to Opus, and the waiting change would have crossed from Anthropic unasked.
- **The picker is at most 14 rows** (`PICKER_CAP`). A longer list drops its blank rows and scrolls, with `a-b of n` in the title; the cursor opens on the model in use and the window scrolls to it. Closing the picker over a full screen leaves at most 4 blank rows under the input. Check 7 above now reads: the test of every provider compares all 14 rows exactly.
- **The detail line** puts where and when before the window: `gpt-6-luna · sent to OpenAI, from the next turn · 1,050k window`, so a narrow picker cuts the window first. The two longest bundled OpenRouter ids still lose the end of `from the next turn` under 85 columns.
- **`/help`** says `at once inside its destination, from the next turn at another`.
- **A refusal of a pick** (`not switched: …`) is kept by the picker and shown on its detail line until the next key. The chat's notice is the session's: the picker neither clears nor shows it.
- **On an area of one row** the warning is written above once, not at every draw.

### For step 3

From the review of 2e. Each is a thing step 3 must keep or decide.

1. **Every new producer of a change request goes through `change_model`.** It is where a change to another destination is asked about. The session's guard drops an unconfirmed crossing, so a producer that goes round `change_model` fails closed, but it fails: the person is told to choose again.
2. **`Sent to` and the skip rule compare against the lead only.** A change of the sidekick, or of a fusion, that adds a destination needs its own row in the warning and its own never-skipped rule.
3. **The lead's builder does not reach the supervisor's client map.** So a change of the sidekick cannot use the client a change of the lead builds.
4. **Every change installs the builder's client, a change inside the provider too.** When ChatGPT plan access lands, the builder must return the plan client for that provider, or a change inside the provider would move billing from the plan to the key (recorded as a requirement on part 4g of `2026-12-17-chatgpt-sign-in-step-4.md`).
5. **The fusion warning is taller.** The rule that `Sent to` is the last row dropped, and that a window too small to show it cannot confirm, must hold for each destination row it adds.
6. **The drain of queued session events before a key runs only for Enter, `s` and `c`.** A new answer key needs the same drain, or it compares destinations with a lead one event old.
7. **A resume still returns to the first model** ("Out of scope", resume). Step 4 changes it.
8. **The picker's height is capped at 14.** Select sidekick and Select fusion add rows to a list that already scrolls with three providers keyed.

---

## Out of scope for every part

Do not start any of these.

- **The sidekick.** Changing it, Select sidekick, the sidekick's message in the warning, each task's own model in the panel. They are step 3. No file under `crates/fusor-supervisor` is touched in step 2.
- **Fusions.** Select fusion, slugs, the Lead and Sidekick rows, the range bar, the spark, the usage tally, the blended rate, the fusion on the status line, `via OpenRouter`. They are step 3.
- **Effort following the pair, and the profile lookup.** Step 3. The lead keeps its launch effort after a change; the OpenAI and OpenRouter builders clamp it to the model as they do today (`openai/request.rs:55`, `openrouter/request.rs:31`).
- **Saving.** The `s` key, Enter saving a default, `/model save`, `/model sidekick`, `/model A+B`, `--fusion`, and the settings keys. They are step 4. The three typed forms keep answering `not available in this build`.
- **Resume returning to the first model.** It is fixed in step 4, not here. Until then:
  - a resume starts on the session's first model, at its first provider, as today (`launch.rs:343`). 2e's note says so when that moves the conversation (Task 13), and changes nothing else;
  - turns the session produced at another destination are in its history, and the replay gives each its origin, so they go out through the view: text, tool calls and results, without the other destination's reasoning;
  - `--model` with a model at the provider the session moved to is still refused, with today's message (`session.rs:311` to `318`);
  - a change that was waiting when the session ended is gone: it is in no record;
  - the earlier spend is restored from the logged costs, at each provider's own prices;
  - no trial covers the first request after a resume, because a resume is not a change. If the first provider refuses, as invalid, a turn the second produced, the run ends, and the next resume meets the same refusal. D23 does not reach this case. The release gate below is what stands against it until step 4.
- **Models signed in to a plan.** Launch at this commit builds every provider from a key (`launch.rs:481` to `487`). The sign-in design adds its own entry to the closure when it lands.
- **Carrying reasoning across destinations by summarising it.** The spec leaves it out.
- **New models, price rows and name rows.** Step 5.
- **`-p`.** It has no live change. `headless.rs` gains only the one ignored field in `drive`'s pattern (part 2d), without which the crate does not build.
- **`/compact`, the setup pages, `docs/headless.md`.**
- **Anything in `crates/fusor-policy`.**

## To verify on the first live run

The spec's first five items are settled by step 2's first live run. No test in this plan makes a live call. Five more follow from decisions made here:

1. That each of the three providers accepts a tool-call id of the form D8 allows, when another provider made it: an Anthropic `toolu_…` id as an OpenAI `call_id`, and the reverse.
2. That OpenAI accepts an `apply_patch_call` input item with no `id`. A foreign patch call is sent so, because its item id is dropped.
3. That an upstream at OpenRouter other than Anthropic's and OpenAI's accepts ids under D8. No such model is in the bundled table.
4. That Anthropic and OpenRouter accept a turn OpenAI produced with an empty message item, once the view has dropped its empty text (D6). That Anthropic refuses an empty text block is believed here, not checked.
5. Whether Anthropic refuses duplicate tool-use ids. The view gives each call of a repeated refused id its own replacement, and leaves a valid id that repeats in one foreign turn as it is (2c review, minor 2).

**These five, and the spec's items 1 and 2, gate the first release that holds 2e.** That release is not cut until each has been run against the real provider and has passed. They are run by a person with keys, by hand, on a build of 2e's merge commit.

What happens if one fails in a session, and why the gate is still needed:

- The first request after a change of destination is covered. The new provider refuses it as invalid, or for the key, the credit or the model (D23), and the trial undoes the change: the conversation goes back to the old model, the request is sent again there, and the chat says so. The session goes on.
- A later request is not covered. The trial is spent at the first request that succeeds. If a provider accepts the first request and refuses a later one as invalid, the run ends with the class of the refusal: the loop returns `stopped_by(..)` (`session.rs:1307`) and the chat exits. It does not stop only the turn, and the person is not left in the chat to change back with `/model`.
- A resume is not covered either ("Out of scope", resume). After the run ends so, a resume returns to the first model, and `--model` at the other provider is refused (`session.rs:540`). If the refused turn is in the history, each resume meets it again.

So the undo keeps a session alive through the likeliest failure, the first request, and the gate is what keeps the other two from reaching a person.

## Noted, not fixed

- Changed by the lead on 2026-12-16, after the 2b review: a person who interrupts a tool round and then asks for a model at another destination no longer waits one turn more. Their next message starts a turn, and the change applies with it (D3). What is left: a change asked for between tool rounds with no interrupt and no message waits for the turn to end, however long the old destination takes.
- A message typed while the lead works is sent at the next safe point, and it starts a turn there (D3). A change to another destination that waits then applies in the middle of what the person may see as one turn.
- A runtime event that arrives after an interrupt, with no message from the person, is not the person speaking: a change to another destination goes on waiting through that request (D3).
- A compaction that a waiting change of destination asked for runs at the start of the next turn, so it summarises the person's new prompt with the rest (2b review, minor 3).
- The warning's Estimate for a change to another destination is the cost at the size when the warning was drawn, and says so: `about $X at this size; more if this turn adds to it`. The change waits for the rest of the turn while the history grows, so the figure is not a ceiling, and the record keeps the figure shown (2b review).
- A change that compacts first still depends on the old destination for its summary: the compaction runs on the old model before the change applies. On a vendor that is failing the summary fails too and the change does not apply, so there the person must choose Enter in the warning, not `c` (2b's second review).
- The session keeps who wrote the last user message only. A later message that only the program wrote, such as a runtime event, hides typed text that no reply has answered yet: a change to another destination then waits until the person speaks again (2b's second review).
- The size shown in the warning counts the blocks the view will drop, so it errs high for a new destination (correction 14).
- `/status` and `-p`'s line name a destination by provider only: `openrouter (lead openai/gpt-6-luna)` (`headless.rs:325` to `338`). The vendor is in the model id. The warning and the notes name the vendor in words.
- A key added while the chat runs is not seen until the next launch (D13).
- A provider's HTTP refusal on the first request after a change of destination, of a class the session does not retry, is undone whatever its cause (D23). A cause the old provider shares, such as a tool schema both refuse, is then refused again there, and the run ends as it would have, one hop and two `model_switch` records later.
- A refusal that arrives inside the event stream, with no HTTP status, is not undone, whatever its class (D23): the run pauses or ends at the new destination as before. The three providers answer a request they cannot read, a bad key and an unknown model with an HTTP error before any stream starts.
- A 2xx answer that is not an event stream is not undone either (D23): the program makes it `Invalid` itself, and the run ends as before.
- An own turn's empty text block goes back to its own provider as stored, as today. Only a foreign one is dropped (D6).
- A change to another destination that is asked for while a refused first request is being undone applies at the undo's resend, when that history is a start (D4, withdrawn). It is what the person asked for last, and it gets a trial of its own.
- OpenAI's key and plan wires are one destination. So reasoning items made on one are "own" on the other after a relaunch with different access, and go back as stored. For the sign-in design to settle before plan access is selectable (2c review).
