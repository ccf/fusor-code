# First run, build steps 1 and 2: the trust question, and a launch that starts

**Spec:** `docs/specs/2026-12-17-first-run.md`, on `main` since pull request 196 merged, read at its last commit, `b8f6325`. Read all of it before building: sections 1, 2 and 6 in full, the two rows of section 3 that part 2a builds, and "Build order". Where the spec's text and this plan's differ on words shown to a person, the spec wins. Where the spec has moved on from `b8f6325`, stop and tell the lead.

**Base commit:** `4a5acc0` on `main`, the merge of pull request 196. Every file and line reference below was checked against `6161888` (`6161888def4d22b2f5e0d7c27abe04fe8b59adea`). Between the two, only two documents under `docs/specs/` changed, so no cited line moved. Part 1a starts at `4a5acc0`. Each later part starts on the merge commit of the part before it.

**What these two steps are.** Today a bare `fusor` cannot be started without a fight. It exits at the trust gate. `--trust PATH` is a usage error. With a `model` in `~/.claude/settings.json` and no key, it reports a missing sidekick when the real fault is the missing key. Steps 1 and 2 make a bare `fusor` ask whether to trust the folder, ask for a key when there is none, never stop on models when a key exists, and offer to save default models. They are one release unit: no release is cut with only some of their parts.

**The unit is ten pull requests.** The spec names five parts. Four of them are over 1,200 changed lines, so each is cut along a seam. Each pull request builds and passes alone on the merge commit of the one before.

| Pull request | What | Code | Tests | Docs | Total | Tests counted |
| --- | --- | --- | --- | --- | --- | --- |
| 1a | A folder never chooses where code is sent | 150 | 400 | 10 | about 560 | 13 |
| 1b-1 | The list reader, and the one function that shows a folder's text safely | 400 | 560 | 0 | about 960 | 24 |
| 1b-2 | The session without the folder's files, by `--no-trust` only | 330 | 640 | 50 | about 1,020 | 15 |
| 1b-3 | The folder's rules, the accepted rules, and the refused rebuild | 300 | 560 | 0 | about 860 | 14 |
| 1b-4 | The trust question, for this session | 420 | 810 | 60 | about 1,290 | 12 and 10 on a real terminal |
| 1c-1 | The trust file's `folders` key, `fusor trust --list` and `--forget`, `--trust PATH` | 400 | 640 | 40 | about 1,080 | 17 |
| 1c-2 | Row 1, the launch check, the change question, the `-p` stops | 380 | 760 | 60 | about 1,200 | 22 and 3 on a real terminal |
| 2a-1 | Keys before models in `-p`; the shared key step; the two one-line notes | 320 | 520 | 30 | about 870 | 12 |
| 2a-2 | The key step, the lead alone and the launch question in the interactive launch | 430 | 700 | 40 | about 1,170 | 10 and 3 on a real terminal |
| 2b | The shared writer and the defaults question | 400 | 700 | 50 | about 1,150 | 14 and 2 on a real terminal |

These figures already hold 40 per cent over a first count, which is what earlier parts ran over. The sum is about 10,150 changed lines. **The stop:** a builder whose pull request passes 1,300 changed lines stops and reports. The builder does not trim tests to fit. 1b-4 is the nearest. Its seam is between Task 9 and Task 10: after Task 9 alone the question exists as functions with unit tests and nothing calls it.

**Between the parts.** Every part leaves a program that is safe and says the truth.

- **After 1a:** a trusted folder's `lead.model` and `sidekick.model` are refused, and its `model` is used only where the person's own lead already goes. Nothing else a person sees has changed. A bare `fusor` still exits 3.
- **After 1b-1:** nothing a person can see has changed. The reader has no caller.
- **After 1b-2:** `fusor --no-trust` and `fusor -p --no-trust` start a lead alone on the person's own settings. A bare `fusor` in an untrusted folder still exits 3, with today's text.
- **After 1b-3:** in a session trusted by `--trust` or `fusor trust`, a rule that a pull or a checkout adds during the session is not applied, and the person is told. Nothing else has changed.
- **After 1b-4:** a bare `fusor` in an untrusted folder asks. It offers this session, a start without the folder's files, and Quit. It asks at every launch, because nothing is remembered yet. `-p` and a launch with no terminal behave as before.
- **After 1c-1:** `fusor trust` also records the folder's device, inode and rules. `fusor trust --list` and `--forget` exist. `--trust PATH` is accepted. Nothing reads the new records at launch yet, so launches behave as after 1b-4.
- **After 1c-2:** the question's first row remembers one folder. A remembered folder is not asked about again until it gains a rule. `-p` in an untrusted folder says the new text.
- **After 2a-1:** `-p` with no key says so even when a lead is named. Outside a repository, and in one with no commit, the note is one line. `fusor setup` behaves as before.
- **After 2a-2:** an interactive launch with no key asks for one. A named lead with no possible sidekick starts alone. A model that cannot run gets a question.
- **After 2b:** a launch with a default not set asks which pair to save. Everything is on.

**Standing rules every part keeps.**

- `crates/fusor-policy` is frozen. No part edits it. If a task seems to need an edit there, stop and tell the lead.
- A folder's own settings never choose who pays or where code is sent, and never grant themselves trust.
- Never read stored login credentials.
- Tests make no request to a real provider. They use a throwaway home and keys that are plainly fake (`sk-ant-test-key`).
- Write the failing test first, then the code.
- **The builder** has this plan, the spec and the repository, works with no network, and cannot commit. In every part these are for the integrator: the commit, the push and the pull request; `cargo test --locked --workspace`; `cargo deny check`; and the terminal rig when the builder's sandbox cannot open a pty. Each part's "Verifying" list is what the builder runs.

## Spec corrections needed

1. **The fixture has no allow rule.** The spec's test `a_folder_allow_rule_does_not_apply_after_no` names the `malicious-repo` fixture. That fixture's settings hold `env`, `apiKeyHelper`, `hooks`, `statusLine` and a refused mode, and no `permissions.allow` (`crates/fusor-code/tests/fixtures/malicious-repo/_claude/settings.json`). The tests write an allow rule into their own copy. The fixture's bytes do not change, so its existing guarantees stay as they are.
2. **1b needs git's answer about the local settings file.** The spec's 1c lists "the tracked-file rule". But the guard of 1b keeps the accepted rules "from the same files the launch check counts", with the answer "git gave at launch". 1b-3 builds that answer. 1c-2 reuses it.
3. **The file lists are short.** These steps also change: `crates/fusor-git/src/{runner,user_repo}.rs`; `crates/fusor-protocol/src/journal.rs`; `crates/fusor-supervisor/src/{reconcile,redact}.rs`; `crates/fusor-tui/src/{lib,resume,models}.rs`; `crates/fusor-tui/tests/terminal.rs`; `crates/fusor-code/src/config_cmd.rs`; a new `crates/fusor-config/src/accepted.rs`; `crates/fusor-config/Cargo.toml` and `Cargo.lock` (one line, correction 4); tests in five crates.
4. **`fusor-config` cannot hash today.** A stored `env` rule holds the SHA-256 of its value, and `fusor-config` has no `sha2` dependency. 1b-3 adds `sha2.workspace = true` to `crates/fusor-config/Cargo.toml`. The crate is already in the workspace and in `Cargo.lock`, so the lock gains one line under `fusor-config` and nothing is downloaded.
5. **The terminal rig cannot start a bare `fusor`.** `Rig::launch` always passes `--trust`, `--no-delegate` and `--model anthropic:claude-opus-5-5` (`crates/fusor-tui/tests/terminal.rs:2036` to `2041`) and then waits for `ready (` (`2089` to `2093`). A question asked before the chat can be driven by this rig, but only through a second way in (1b-4, Task 10).
6. **In 1b the question has three rows.** The spec says row 1 is "not yet drawn" in 1b and gives no numbering for that. 1b-4 numbers its three rows 1 to 3. 1c-2 adds the first row and they become 2 to 4 (decision D6).
7. **`/resume` in the chat cannot "print the line and change nothing".** Today `/resume` ends the chat and opens the session picker (`tui_cmd.rs:326` to `332`, the loop at `79` to `100`). A session of the other kind is shown in the picker with the refusal as its notice, and cannot be chosen (decision D10).
8. **"At each resume" records nothing new.** A resume across trust states is refused both ways, so a session's kind never changes. The record is written once, at the start of a session without the folder's files (decision D9).
9. **`-p --no-trust` needs no `--land`.** The spec says it "runs the lead alone". Today `-p` without `--land` or `--no-delegate` is exit 2, before the trust check (`launch.rs:249` to `252`). `--no-trust` counts as `--no-delegate` for that check (decision D8).
10. **The harness-copy line belongs to no step.** Section 3 gives `fusor: delegation is off: <reason in one line>. The lead works alone.` for a harness copy that cannot be made. The build order puts only the two lines for "no repository" and "no commit" in 2a, and step 3 does not list it. This plan leaves every other delegation-off reason as it is today.
11. **`fusor trust` fails with exit 1 today, and the cap is exit 3.** Every failure of `fusor trust` returns `exit::FAILED` (`trust_cmd.rs:17`, `25`, `41`, `46`). The spec gives exit 3 for a folder past the cap. 1c-1 follows the spec for the cap alone and leaves the others.
12. **The launch question's key row is not given for an OpenAI key alone.** The spec shows `Enter an OpenAI key` for a missing OpenAI key. For `With an OpenAI key alone, no default fusion can run.` this plan uses `Enter an Anthropic key` (decision D22).
13. **The defaults question and a named model.** The spec says a pick "is saved and this session starts on it". With `--model` or `--sidekick-model`, or on a resume, the session cannot both keep the named model and start on the pick. The question is not asked then (decision D25).
14. **The no-terminal text.** Section 1 gives a shorter text for a launch with no terminal. The build order puts it in step 3. These parts leave today's text (`tui_cmd.rs:42` to `45`), which a test pins.

## Needs the owner

1. **A folder that its group can write is common on Linux.** The spec refuses to remember a folder whose mode lets others write, by the test `trust.rs` applies to its own file: any of the bits `0o022` (`trust.rs:324`). Where the default mask is `002`, every directory a person makes is mode `775`. There the first row would never be offered, and the "one Enter, not asked again" of proposal 3 would not hold. The plan builds the spec's rule in one function (`row_one_refusal`, 1c-2 Task 14). The other choice is to refuse only a folder that everyone can write (`0o002`). A changed answer touches that function and two tests.
2. **The writer and a linked settings file.** The spec says a linked `~/.fusor/settings.json` is written through the link, as today, and a test pins that (`setup.rs:381`). The task that asked for this plan spoke of refusing to write through a link, or into a file others can write. The plan follows the spec. The rule is one function (`settle`, 2b Task 22). A ruling to refuse changes that function and two tests.
3. **A folder's `default` mode is no rule.** The spec says so. A folder's settings are read above the person's own (`settings.rs:808` to `823`), so a folder's `defaultMode: default` replaces a stricter mode in the person's own file, such as `plan`, with no question. It is as today. The plan builds the spec. A changed answer touches `folder_rules` (1b-3 Task 6).

## Which tasks hang on which proposal

The spec's list "Proposed with this spec, awaiting the owner" is not answered. Every task is planned to the proposal's stated default. A changed answer touches the tasks named here and no others.

| Proposal | Tasks |
| --- | --- |
| 1. One Enter remembers an ordinary folder | 14 (the first row and where the mark starts). With "no row is ever marked": also 9 (the mark in 1b-4) |
| 2. Rules shown, no row marked; the keys that answer nothing | 2, 3 (the reader's rules); 9 (the two forms) |
| 3. Remembered trust covers one folder | 5 (no on-demand load from a nested repository); 11 (the record's device and inode); 14 (`row_one_refusal`) |
| 4. New rules ask again | 6, 7, 8 (the rules, git's answer, the guard); 11 (the stored rules and the cap); 15, 16 (the launch check, the `-p` stop, the change question) |
| 5. "No" starts a session without the folder's files | 4, 5 (the session, `--no-trust`, the refused resume); 9, 10 (the row, the home rule) |
| 6. One release, the destination rule first | 1; and the release is not cut before 2b merges |
| 7. The defaults question | 22, 23 |
| 8. With no key, the interactive launch asks | 18 (the shared step); 20 (its use at launch) |
| 9. The lead works alone with one line | 17, 19 (the `-p` text and the two notes); 20 (the lead alone) |
| 10. The launch question | 21 |
| 11. `-p` with no `--land` holds | None. Today's exit 2 stays, and `p_without_land_flag_exits_2` pins it |
| 12, 14, 15 | None. Steps 4 and 6 and memory are not in this plan |
| 13. Smaller changes | 22 (mode 0600 for a new settings file); 12, 13 (`--list`, `--forget`, `--trust PATH`); 5, 19 (the `/status` lines) |

## What is there today

- **The launch.** `main` sends a bare `fusor` to `tui_cmd::run` and `-p` to `headless::run` (`main.rs:138` to `150`). Both reach one function, `prepare_resuming` (`launch.rs:224`). Its order is: the `-p` prompt and `--land` (`233` to `253`); the permission mode flag (`254` to `266`); trust (`268` to `279`); settings (`281`); the budget (`289` to `301`); the sandbox switch (`305` to `319`); instruction files (`320`); keys (`331`); the session to resume (`340` to `346`); repository discovery (`350`); the models (`352` to `363`); the policy (`427` to `441`); prices (`446` to `454`); the sidekick's checks (`457` to `467`); each used provider's key (`485` to `490`); `.fusorignore` (`507` to `515`); delegation (`607` to `643`); the lead session (`674` to `693`); the on-demand loader (`719` to `720`).
- **Trust at launch.** `trust_cmd::for_run` (`trust_cmd.rs:55` to `83`) gives a `TrustView`. With `--trust` it is a grant for this run, made without reading `trust.json`; the root, the home directory and anything above home are refused with exit 3 (`62` to `66`). Otherwise it is the stored trust, and a broken file is exit 3 with its fix. An untrusted root is exit 3 (`launch.rs:272` to `279`). `-p` with no `--land` is exit 2 before that (`249` to `252`).
- **The trust file.** `TrustStore` (`trust.rs:120` to `127`) holds `dirs` and `content`. `parse` (`355` to `398`) reads those two keys and ignores any other top-level key. `save` (`241` to `253`) writes those two keys, so a key it does not know is dropped. `update` (`223` to `239`) merges what is on disk before it writes. A listed directory trusts everything below it: `state_for` compares with `starts_with` (`292` to `301`). `too_broad` (`308` to `310`) is the root, the home directory or above. The file and its directory must not be writable by others (`324`, `337`) and must be owned by the person (`341` to `344`). `fusor trust [DIR]` is the only writer (`trust_cmd.rs:12` to `50`).
- **Settings.** `load_settings` (`settings.rs:780` to `844`) reads the folder's three files only when given `TrustState::Trusted` (`809` to `813`). The three are `PROJECT_SETTINGS_FILES` (`772` to `776`). `sanitise` (`897`) drops what a folder may not set: `REPO_REFUSED_KEYS` (`105` to `129`), a mode outside `REPO_ALLOWED_MODES` (`134`), and the `env` names `is_refused_repo_env` refuses (`1060` to `1076`). `lead.model` and `sidekick.model` are Fusor keys (`72`, `73`) that a folder's `.fusor/settings.json` may set today. `model`, `fallbackModel`, `advisorModel` and `modelOverrides` are known keys for every scope (`316` to `327`). `MergedSettings::model` (`589`) returns the highest layer's value, and a folder's layers are above the person's. No production code reads a settings file's `env` block: `MergedSettings::env` (`568`) is called only by a test, and `user_env` (`580`) holds the person's own entries.
- **The models.** `choose_models` (`headless.rs:122` to `213`) takes the lead from `--model`, else `lead.model`, else `model`, else the default pairing. When the lead is named and the keys give no pairing it returns `ModelError::NoSidekick` (`191` to `200`), whose text is the misleading one (`92` to `96`). `default_pairing` (`pairing.rs:66` to `91`) knows three pairs. `NoPairing` has two texts (`36` to `52`). `Destination` (`fusor-provider/src/destination.rs:5` to `9`) is a provider and, at OpenRouter, a vendor.
- **The policy rebuild.** `policy_loader` (`headless.rs:558` to `582`) returns a closure that reads the settings files and builds the policy. Launch builds the first policy with it (`launch.rs:427` to `441`) and gives the same closure to the supervisor. `ensure_policy` (`fusor-supervisor/src/approvals.rs:304` to `338`) calls it again when a policy file's hash changes. When the closure returns an error, every task keeps the last good policy, the lead gets a `policy_rebuild_failed` event with the reason, and nothing is delegated or restarted until the files change again (`324` to `336`, `342` to `351`). A session with no supervisor never calls the closure again.
- **Instruction files.** `load_launch_instructions` (`instructions.rs:57` to `116`) loads the folder's files only when its `trust` argument says the root is trusted (`86`). `OnDemand` (`124`) loads nested files as paths are touched; its walk goes from the project root down to the touched path and does not look for a `.git` on the way (`253` to `267`). Launch builds it only for a trusted root (`launch.rs:719` to `720`). A sidekick's loader is built in `supervisor.rs:1908`.
- **Sessions.** A session's journal takes entries such as `ModeChanged` (`fusor-protocol/src/journal.rs:519`), which launch writes with `record_mode` (`launch.rs:118` to `131`). `has_supervisor_records` (`fusor-supervisor/src/reconcile.rs:47` to `51`) treats any entry other than `ModeChanged` as a sign the session delegated. `resumable` (`launch.rs:921` to `944`) refuses a session of another folder. The picker's rows are built by `choices` (`fusor-tui/src/resume.rs:386` to `444`); a row with a `notice` cannot be chosen (`523` to `528`).
- **The chat's terminal code.** `Input` (`fusor-tui/src/lib.rs:156`) is the process's one input queue; its reader thread starts at the first call of `events` (`234` to `326`) and is paused when the returned stream is dropped (`216` to `231`). `enter` (`423` to `434`) turns on raw mode and bracketed paste and sets a panic hook that restores the terminal. `leave` (`436` to `447`) undoes it. `restore_terminal` (`405`) is safe to call from anywhere. `resume::pick` (`resume.rs:584` to `647`) is the one list drawn before a chat: an inline viewport, keys from `input.events()`, erased when done. `tui_cmd::find` (`tui_cmd.rs:157` to `174`) waits on it beside SIGINT and SIGTERM and exits 130 after restoring the terminal. `PAUSE` is one second (`fusor-tui/src/approvals.rs:142`).
- **Setup.** `setup::run` (`setup.rs:103`) asks for each missing key with `ask` (`67` to `79`), tests it (`163` to `179`), stores typed keys (`243` to `260`), and writes the pairing with `write_pairing` (`341` to `372`). A new settings file gets mode 0644 (`369`). A linked file is written through the link (`345`). `credentials::write_whole` (`credentials.rs:144`) writes a temporary file and renames it.
- **Delegation off.** `UserRepo::discover` returns `GitError::Refused` with a sentence for a directory that is no work tree (`fusor-git/src/user_repo.rs:82` to `92`) and for a repository with no commit (`117` to `120`). Launch prints `fusor: delegation off: <reason>` once (`launch.rs:670` to `672`).
- **The rig.** `crates/fusor-tui/tests/terminal.rs` starts a real `fusor`, built with the `test-rig` features, in a pty (`2005` to `2095`). With `FUSOR_FAKE_PROVIDER` set, launch uses a scripted provider and checks no key (`launch.rs:476` to `484`). `Rig::shell` (`1965`) starts the program from a shell command.

## Decisions the spec leaves open

**The reader.**

- **D1. The reader lives in `crates/fusor-tui/src/ask.rs`** and draws as `resume::pick` does: an inline viewport on stdout, keys from `Input`. Reason: one terminal owner and one input queue for the process; a second reader of stdin would race the first.
- **D2. The question's text is printed first, as plain lines, and only the rows and the footer are the live region.** The text stays in the scrollback. The live region is erased at the answer and one line says what was chosen. Reason: a long question must not be cut by a short window, and the rules a person accepted stay readable above.
- **D3. A key takes effect only after 50 milliseconds with no other input.** The reader holds each key. Any event that arrives within 50 milliseconds of it voids both. Reason: it is the only way to make "keys that arrive together do nothing" true of the first key of a burst too.
- **D4. The pause is measured when Fusor receives the key.** A reader that the machine starves for more than a second could hand over a key pressed earlier. The typed-ahead drain and the burst rule still cover it unless it is one key alone. Reason: the kernel does not stamp keys. Noted, not fixed.
- **D5. When the window is too short for the rows, no answer is taken.** The live region says `Make the window taller to answer.` Esc and Ctrl+C still work. Reason: a row the person cannot see must not be chosen.
- **D6. In 1b-4 the three rows are numbered 1 to 3.** Reason: correction 6; a gap in the numbers would be a puzzle in a build that is never released alone.
- **D7. The lines a question leaves are printed on stderr and also shown as the chat's first notes.** Reason: the chat's first screen pushes what is above it into the scrollback (`lib.rs:412` to `421`), and a person should still see that the session runs without the folder's files.

**Trust.**

- **D8. `--no-trust` counts as `--no-delegate` for the `--land` check.** `--land` with it gets the note `fusor: --land has no effect with --no-trust`. In `-p` the flag says one line, `fusor: running without this folder's files; the lead works alone`. Reason: correction 9; the spec gives a line for the chat only.
- **D9. The record is a journal entry, `FolderFiles { loaded: false }`, written once when a session starts without the folder's files.** A session with no such entry was started with them. Reason: the journal already holds what a session was started under (`ModeChanged`), and a field in `SessionMeta` would change about thirty literals in seven crates.
- **D10. In the picker a session of the other kind shows the refusal as its notice.** `--resume ID` and `--continue` exit 2 with the line. Reason: correction 7.
- **D11. An on-demand load stops at a nested repository unless the trust covers a tree.** A tree is a `dirs` entry (`fusor trust DIR`) or `--trust`, whose own line says "and everything below it". A remembered folder and a session answer cover one folder. Reason: the spec keeps today's meaning for `fusor trust DIR`, and `--trust` "is as today".
- **D12. A `folders` record governs its own path.** The order of the lookup for a folder: a `dirs` entry strictly above it trusts it, with nothing checked; else a `folders` record for it is checked for device, inode and rules; else a `dirs` entry equal to it trusts it and an interactive launch writes its record; else it is not trusted. Reason: the spec's table, row by row.
- **D13. `--trust PATH` grants the folder, not PATH.** PATH only says which folder is meant. A PATH that does not exist is exit 2 with the system's error. Reason: the spec's words, "it lets a script say which folder it means".
- **D14. The home rule comes before the flags' question, not before `--trust`.** In the home directory, `--trust` is exit 3 as today; `--no-trust` runs; a bare `fusor` starts without the folder's files and says why; `-p` with neither flag is exit 3. Reason: the spec, and no `-p` exit code moves.
- **D15. `fusor trust --list` prints `PATH  COVERS  STATE`.** COVERS is `this folder` or `and everything below`. STATE is empty or one of the spec's four words. A path in both `dirs` and `folders` is one line. Reason: one line per path, as the spec says.
- **D16. A folder's rule that the policy would ignore still counts as a rule.** Reason: the question must not need the policy's parser to decide its form, and counting more can only ask more.

**The models.**

- **D17. The folder's `model` is judged inside `choose_models`.** `MergedSettings` gains `own_model`, the `model` of the highest layer that is not a folder's. Reason: the rule needs both leads, and `choose_models` is where a lead is worked out for `-p`, the chat and `fusor config report`.
- **D18. `NoPairing`'s two texts stay.** The new `-p` text for no key is printed by launch. Reason: `fusor setup` prints `NoPairing` (`setup.rs:263` to `273`) and tests pin it.
- **D19. A "no work tree" and a "no commits" refusal become two variants of `GitError`,** with today's sentences as their text. Reason: launch must tell them apart without matching on words, and the recorded `fusor.delegation` status must not change.
- **D20. `fusor.delegation` in `-p`'s JSON keeps its text.** Only the stderr line changes. Reason: scripts read the JSON.
- **D21. An answer to a pre-chat question lasts for the process.** `/clear` and `/resume` do not ask again. Reason: the spec says so for trust; one rule for all.
- **D22. The key row names the provider whose key is missing.** For an OpenAI key alone it is `Enter an Anthropic key`. Reason: correction 12; an Anthropic key is what gives the default fusion.
- **D23. Rates are printed as `$4/$20`:** the base input and output rates per million tokens, with no decimals for a whole number and at least two otherwise. Reason: the spec's examples.
- **D24. In a session that cannot delegate, a row of the launch question names the lead alone.** Reason: a row must say what will run.
- **D25. The defaults question is asked only at the first chat of a process, for a new session, with no `--model` and no `--sidekick-model`.** Reason: correction 13.
- **D26. A new destination's question reads `A ✦ B sends code to X as well as Y.`** X is every destination of the row that the pair in use does not have; Y is every destination of the pair in use. Reason: the spec's one example, said for every case.
- **D27. A settings file that cannot be written for another reason says `Not saved: ~/.fusor/settings.json: <the system's error>. Fusor will ask again next time.`** Reason: the spec gives the text for one cause only.
- **D28. The path `~/.fusor/…` in a line is the real path with the home directory written `~`.** Reason: `FUSOR_HOME` can move it.

## The design the parts share

### The one function that shows a folder's text

`crates/fusor-tui/src/ask.rs`:

```rust
/// A string a folder controls, made safe to print: each control character (newline and
/// tab included, and the escape that starts a sequence) and each Unicode direction mark
/// becomes `?`. Nothing is cut.
pub fn shown_safely(text: &str) -> String;

/// `shown_safely`, cut at 80 characters.
pub fn shown_rule(text: &str) -> String;
```

A control character is `char::is_control`. The direction marks are U+061C, U+200E, U+200F, U+202A to U+202E and U+2066 to U+2069. A path that is not UTF-8 is converted with `to_string_lossy` first. `lib.rs` exports both. Every line that names the folder goes through `shown_safely`: the question, the lines it leaves, the `-p` and `--trust` lines, the resume lines, `fusor trust` and its two flags, and the reason in a delegation-off line. Text is made safe only when it is shown. It is stored and compared as it is.

### The list reader

One component reads every question of these steps: the trust question, the change question, the launch question, the defaults question and its second question.

```rust
pub struct Question {
    /// Printed once, as plain lines, before the rows. The caller has made them safe.
    pub text: Vec<String>,
    pub rows: Vec<Row>,
    /// The row the mark starts on. `None`: no row is marked.
    pub marked: Option<usize>,
    pub footer: String,
}
pub struct Row {
    pub label: String,
    /// A second line under the label, indented.
    pub detail: Option<String>,
    /// Why the row cannot be taken. The row is drawn dim and the mark cannot rest on it.
    pub not_offered: Option<String>,
}
pub enum Answer { Row(usize), Esc, Interrupt }

/// The rules for keys, with no terminal and no clock of its own.
pub struct Asking { /* the question, the mark, when it was drawn, the key held */ }
pub enum Step { Wait, Redraw, Done(Answer) }
impl Asking {
    pub fn new(question: Question, drawn: Instant) -> Self;
    pub fn on_event(&mut self, event: &Event, now: Instant) -> Step;
    pub fn on_tick(&mut self, now: Instant) -> Step;
    pub fn lines(&self, fits: bool) -> Vec<Line<'static>>;
}

/// Asks on this process's terminal. An error, or the end of input, is for the caller to
/// treat as `Interrupt`.
pub async fn ask(question: Question, input: &mut Input) -> std::io::Result<Answer>;
```

**How `ask` runs.**

1. If stdin or stdout is not a terminal it returns `Answer::Interrupt` and reads nothing. No caller reaches it that way: `tui_cmd::run` has already exited 2 (`tui_cmd.rs:41` to `47`).
2. It prints `question.text` and a blank line to stdout, in cooked mode.
3. It calls `crate::enter()`: raw mode, bracketed paste on, and the panic hook that restores the terminal.
4. It makes an inline viewport as tall as the rows, their detail lines, one blank line and the footer, and draws.
5. **It throws away input that was waiting.** While `fusor_tools::poll_input(&stdin, Duration::ZERO)` says there is input, it reads up to 1,024 bytes from file descriptor 0 and drops them. The reader thread is not running then: it starts at the first `input.events()`, and between questions it is paused.
6. It takes `drawn = Instant::now()` and makes `Asking::new`. Only then does it call `input.events()`.
7. It loops on three things: the next event, a 10 millisecond tick while a key is held, and the 100 millisecond check of the window's size that `pick` makes (`resume.rs:606`, `632`). It redraws on `Step::Redraw`.
8. At `Done`, or at an error, or at the end of the stream, it erases the live region as `pick` does (`resume.rs:637` to `642`) and calls `crate::leave(false)`. It leaves on every path out of the function: the terminal code sits in one inner block and `leave` follows it, as in `pick` (`598` to `645`).

**The rules `Asking` keeps.** They hold for every question.

| Input | What it does |
| --- | --- |
| Ctrl+C | `Done(Interrupt)` at once: inside the pause, inside a burst, with a key held |
| Any other event within `PAUSE` of `drawn` | Nothing |
| A paste | Nothing. It voids a held key |
| A key release | Nothing |
| A key that arrives less than 50 milliseconds after the last event | Nothing. It voids a held key |
| Any other key | It is held. `on_tick` applies it once 50 milliseconds pass with no other event |
| A resize | `Redraw` |

A held key, once applied: Up and Down move the mark over the rows that are offered; from no mark, Down goes to the first offered row and Up to the last. A digit moves the mark to its row if that row is offered, and chooses nothing. Enter gives `Done(Row(marked))`; with no row marked it does nothing. Esc gives `Done(Esc)`. A letter does nothing. When `fits` is false only Esc and Ctrl+C do anything.

So in a folder with rules the least that trusts it is a move, then Enter, each on its own, after the rules were on screen for a second.

**Every way out restores the terminal.**

- **An answer, an error, a closed terminal:** `leave(false)` at the end of `ask`.
- **A panic:** the hook `enter` sets (`lib.rs:428` to `432`).
- **A signal:** Ctrl+C is a key in raw mode, so it is `Interrupt`. A SIGINT or SIGTERM from outside is caught by the caller. `first_run::ask_or_signal` (1b-4) waits on `ask` beside both signals, as `tui_cmd::find` does. On a signal it calls `fusor_tui::restore_terminal()` and the launch exits 130. Every question of these steps goes through that one function.

**How it is tested without flakiness.**

- **Unit tests drive `Asking` with instants they make up.** No test sleeps and no test opens a terminal. The clock is the `now` argument. The key source is the events the test passes.
- **A few tests use a real pty,** through the rig. They wait 1.3 seconds after they see the question before a key that must count, and leave 150 milliseconds between keys.
- **A test for a key that must not count cannot rely on being fast.** Two rig-only variables, read only in a build with the `test-rig` feature and debug assertions, as `FUSOR_RIG_STALL_READER` is (`lib.rs:253` to `256`): `FUSOR_RIG_ASK_PAUSE_MS` and `FUSOR_RIG_ASK_BURST_MS` replace the two times. A test of the pause sets the first to 30,000, presses Enter, sees that nothing happened, and ends with Ctrl+C. A test of the burst sets the second to 30,000.
- **Typed-ahead input** is tested through `Rig::shell`: the shell sleeps for a second before it starts `fusor`, and the test writes Enter at once, so the key is waiting when the question is drawn.

### The trust decision

A new file, `crates/fusor-code/src/first_run.rs`, holds what a launch decides before it loads anything from the folder.

```rust
/// What this process decided about the folder. Made once; `/clear` and `/resume` keep it.
#[derive(Clone)]
pub(crate) enum Folder {
    /// The folder's files load.
    With(Trusted),
    /// A session without the folder's files.
    Without,
}
#[derive(Clone)]
pub(crate) struct Trusted {
    /// What the loaders ask.
    pub view: TrustView,
    pub how: How,
    /// Whether the trust covers repositories below the folder (D11).
    pub tree: bool,
    /// The rules accepted, for the guard. Filled from 1b-3 on.
    pub accepted: Arc<Accepted>,
}
#[derive(Clone, Copy)]
pub(crate) enum How { Remembered, Session }

/// For `-p`: never asks.
pub(crate) fn unattended(process: &Process, args: &RunArgs) -> Result<Folder, u8>;
/// For the chat: asks when it must.
pub(crate) async fn attended(process: &Process, args: &RunArgs, input: &mut Input) -> Result<Folder, u8>;
```

`tui_cmd::run` calls `attended` once, before its loop and before any session is looked for. It keeps the answer in a value that lives as long as the process, and passes it to `find` and to every `prepare`. `-p` calls `unattended` inside `prepare_resuming`, where `trust_cmd::for_run` is called today (`launch.rs:270`).

**A session without the folder's files.** `prepare_resuming` honours `Folder::Without` in every place that reads the folder:

| Place | Today | Without the folder's files |
| --- | --- | --- |
| `load_settings` (`launch.rs:281`) | the trust state | `TrustState::Untrusted`: the three files are not opened |
| `load_launch_instructions` (`320`) | the view | a closure that answers `Untrusted`: the person's own files only |
| `policy_loader` (`427` to `437`) | `LoadOptions.trust` | `Untrusted`, at the first build and at every rebuild |
| `OnDemand` (`719` to `720`) | built when trusted | not built, so nothing loads on demand, a path-scoped rule of the person's included |
| `UserRepo::discover` (`350`) | always called | not called. Fusor runs no git command in the folder |
| Delegation (`607` to `643`) | by the keys and the repository | off, with the status `off: this folder's files are not loaded`. No sidekick is chosen, priced or keyed |
| The reconcile of a resumed session (`682` to `690`) | when a repository was found | not reached: a session that delegated was started with the folder's files, and its resume is refused |
| `.fusorignore` (`507` to `515`) | read from the repository's root | read from the project root. It only restricts |
| The generic line (`670` to `672`) | `fusor: delegation off: …` | not printed. The session has said its own line |
| The journal | nothing | `FolderFiles { loaded: false }`, once, when a new session is made (D9) |
| `resumable` (`921` to `944`) | the folder must match | the kind must match too, else exit 2 with the spec's line |
| `/status` | no trust line | `trust: none (this folder's files are not loaded)` |

The two refusals, exit 2, with no model called:

```
fusor: session 3f2a91 was started with this folder's files, and this launch is without them. Trust the folder to resume it, or start a new session.
fusor: session 3f2a91 was started without this folder's files. Answer No at the question, or pass --no-trust, to resume it; or start a new session.
```

The session's id is written as today's lines write it (`launch.rs:927`).

### The folder's rules and the accepted rules

A new file, `crates/fusor-config/src/accepted.rs`:

```rust
/// One thing a folder's settings would let Fusor do without asking.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// One entry of `permissions.allow`, as the file holds it.
    Allow(String),
    /// The NAME of an `env` entry and the SHA-256 of its value, in lowercase hex.
    Env { name: String, digest: String },
    /// `acceptEdits`, `plan` or `dontAsk`, in Fusor's own spelling. `default` is no rule.
    Mode(&'static str),
}

/// A folder's rules, read from its settings files and applied to nothing.
pub struct FolderRules {
    /// The canonical form: no duplicates, sorted by kind and then by bytes.
    pub rules: BTreeSet<Rule>,
    /// Each rule with the file it is in now, for a question. Bash allow rules first, then
    /// other allow rules, then the mode, then `env`.
    pub shown: Vec<(Rule, &'static str)>,
}

/// Reads `.fusor/settings.json` and `.claude/settings.json`, and `.claude/settings.local.json`
/// when `local` says to. Each file is cleaned as its own scope, so what a folder may not
/// set is gone before a rule is counted. A file that does not parse carries nothing.
pub fn folder_rules(paths: &ConfigPaths, fs: &dyn ReadFs, local: bool) -> FolderRules;

/// The rules in `now` that are not in `accepted`. Empty means "the same rules or fewer".
pub fn new_rules<'a>(now: &'a BTreeSet<Rule>, accepted: &BTreeSet<Rule>) -> Vec<&'a Rule>;
/// The rules in `accepted` that `now` no longer has.
pub fn removed_rules<'a>(now: &BTreeSet<Rule>, accepted: &'a BTreeSet<Rule>) -> Vec<&'a Rule>;
```

- `folder_rules` uses `read_object` (`settings.rs:865`) and `sanitise` (`897`), which become `pub(crate)`. It builds no `MergedSettings` and applies nothing.
- The mode that would apply is the first of the three files, in the order of `PROJECT_SETTINGS_FILES`, that sets one.
- One function builds the canonical form and one compares. The first question, the launch check, the change question, the guard and `fusor trust --list` all call them.
- **Git's answer about the local file.** `crates/fusor-git/src/user_repo.rs` gains `pub fn tracks(root: &Path, file: &Path) -> bool`. It runs `git ls-files --error-unmatch -- FILE` in `root` with the hardening every runner passes (`runner.rs:25` to `30`). It returns false without running git when `root` holds no `.git`. When git cannot be run it returns true, so the file counts and a question can only be asked more often. It is called only after the folder is trusted, once, at launch. The answer is kept for the session.

```rust
// first_run.rs
pub(crate) struct Accepted {
    pub rules: BTreeSet<Rule>,
    /// Git's answer at launch: whether `.claude/settings.local.json` counts.
    pub local: bool,
}
```

### The guard during a session

`LoadOptions` (`headless.rs:540` to `552`) gains two fields:

```rust
/// The rules accepted at launch. `None` when the folder's files are not loaded.
pub accepted: Option<Arc<Accepted>>,
/// Tells the person, once for each distinct set of new rules.
pub told: Arc<dyn Fn(&str) + Send + Sync>,
```

In `policy_loader`'s closure, before `load_settings` (`headless.rs:566`): when `accepted` is given, read `folder_rules(&paths, &fs, accepted.local)` and call `new_rules`. If any rule is new, call `told` with the spec's line and return `Err("this folder's settings gained a rule you did not accept".into())`. The supervisor then takes the path it takes today for a failed rebuild (`approvals.rs:324` to `336`): the last good policy stays, the lead is told, and nothing is delegated or restarted until the files change again. When they change back, the closure succeeds and the rebuild goes through.

```
This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor to review the new ones.
```

- In `-p`, `told` prints it on stderr with the `fusor: ` prefix.
- In the chat, `told` sends it down a channel. `TuiLaunch` gains one field, `first_run: FirstRun`, with `Default`:

```rust
pub struct FirstRun {
    /// `/status`'s trust line.
    pub trust: String,
    /// Why delegation is off, for `/status`. Filled from 2a-1 on.
    pub delegation_off: Option<String>,
    /// Lines the launch said, shown as the chat's first notes (D7).
    pub notes: Vec<String>,
    /// Lines the launch's policy loader says later.
    pub told: Option<mpsc::UnboundedReceiver<String>>,
}
```

`Chat::start` writes `notes` with `app.transcript.note` where it writes `cache_note` (`lib.rs:647`, `688`). The chat's loop (`lib.rs:1095`) gains one arm that writes each `told` line as a note.

- The first build at launch passes the same check with the rules just accepted, so it cannot fail there.
- The policy crate is not touched. The check reads files and returns an error from a closure the supervisor already calls.

### The trust file

`trust.json` gains one top-level key. `dirs` and `content` are as today.

```json
"folders": {
  "/Users/you/src/app": {
    "device": 16777234,
    "inode": 4411,
    "rules": [
      ["allow", "Bash(npm run deploy:*)"],
      ["env", "NODE_ENV", "<sha256 of the value>"],
      ["mode", "acceptEdits"]
    ]
  }
}
```

- **The key** is the folder's canonical path, as `dirs` entries are written. It must pass the checks `parse` makes of a `dirs` entry (`trust.rs:365` to `377`): absolute, resolved, not too broad. A record that fails makes the whole file corrupt, as a bad `dirs` entry does.
- **`rules`** is the canonical form. A record with no `rules` field is read as "none recorded". An empty list is "accepted with no rules".
- **The cap:** 200 rules and 16 KiB of rule text (the bytes of each allow text and each `env` name). `TrustStore::remember` refuses more with a new `TrustError::TooManyRules { dir, count }`.
- **This build reads an old file:** no `folders` key gives an empty map. Nothing else changes.
- **An older build reads a new file:** `parse` ignores `folders`. If that build rewrites the file, the key is dropped, and this build asks again. The spec accepts that.
- **`update`** (`trust.rs:223`) merges the `folders` on disk before it writes, as it merges `dirs`, so two processes do not lose each other's records. A record this process forgot is not brought back: `forget` writes without that key's merge.

```rust
pub struct FolderRecord { pub device: u64, pub inode: u64, pub rules: Option<BTreeSet<Rule>> }
pub enum Lookup {
    /// A `dirs` entry strictly above the folder. Nothing is checked.
    Tree,
    /// A record for the folder whose device and inode match.
    Folder { rules: Option<BTreeSet<Rule>>, tree: bool },
    /// A record for the folder whose device or inode differs.
    Replaced,
    /// A `dirs` entry equal to the folder, with no record.
    ListedOnly,
    None,
}
impl TrustStore {
    pub fn lookup(&self, folder: &Path) -> Lookup;                  // decision D12
    pub fn remember(&mut self, folder: &Path, rules: &BTreeSet<Rule>) -> Result<(), TrustError>;
    pub fn forget(&mut self, folder: &Path) -> Result<Forgotten, TrustError>;
    pub fn entries(&self) -> Vec<Entry>;                            // for --list
}
```

`lookup` resolves the queried path and compares stored keys as written, as `state_for` does (`trust.rs:292` to `301`). So a link to a remembered folder is trusted, and a link swapped in later carries no trust. `remember` refuses what `trust_dir` refuses (`159` to `175`): too broad, not a directory, not UTF-8.

### Keys before models

`first_run.rs` gains one function that both modes call where `choose_models` is called today (`launch.rs:352` to `363`):

```rust
pub(crate) enum Plan {
    /// These models run.
    Run(Models),
    /// No key at all.
    NoKey,
    /// The lead can run and the keys give no sidekick.
    LeadAlone(Models),
    /// A model the launch would use cannot run.
    Cannot(Cannot),
}
pub(crate) struct Cannot {
    pub which: Which,          // Lead, Sidekick, or NoFusion (an OpenAI key alone, nothing named)
    pub model: Option<ModelRef>,
    pub why: Why,              // NoKey(ProviderId), NoPrice, NotBuilt
    /// The settings file the model came from, when it is not `~/.fusor/settings.json`.
    pub source: Option<PathBuf>,
    /// Today's sentence for this stop, which `-p` prints.
    pub today: String,
}
pub(crate) fn plan(/* flags, settings, env, keys, prices, may_delegate */) -> Result<Plan, ModelError>;
```

`plan` makes the checks launch makes today, in a new order: any key at all; the lead (`choose_models`, `built`, `require_ref`, `provider_key`); then, when the session can delegate, the sidekick the same way. `-p` turns every result but `Run` into exit 2. The chat asks. The checks at `launch.rs:382` to `385`, `451` to `467` and `485` to `490` stay where they are as a second line: after `plan` they cannot fail.

## What a launch prints and returns, by state

`-p` never asks. A launch with no terminal never asks and never reaches the trust check.

| State | `fusor -p PROMPT --land hold` | `fusor` with no terminal | From |
| --- | --- | --- | --- |
| Not trusted | Exit 3. Today's text until 1c-2, then `fusor: /path is not trusted, and -p never asks. Run fusor trust once, or pass --trust for this run, or --no-trust to run without the folder's files.` | Exit 2, today's text | pinned today |
| `--trust` | Runs. `fusor: trusting /path and everything below it for this run only`, as today | Exit 2 | pinned today |
| `--trust` in the home directory | Exit 3, `refusing to trust …`, as today | Exit 2 | pinned today |
| `--trust PATH` naming another folder | Exit 2: `fusor: --trust names /x, but this session runs in /y.` | Exit 2 | 1c-1 |
| `--no-trust` | Runs the lead alone on the person's own settings. `fusor.delegation` is `off: this folder's files are not loaded` | Exit 2 | 1b-2 |
| `--trust --no-trust` | Exit 2, the parser's error | Exit 2, the parser's error | 1b-2 |
| Trusted by `fusor trust` | Runs, as today | Exit 2 | pinned today |
| Remembered, same rules or fewer | Runs. Writes nothing | Exit 2 | 1c-2 |
| Remembered, a new rule, or the directory replaced | Exit 3: `fusor: /path changed since you trusted it. Run fusor trust to accept it, or pass --trust.` | Exit 2 | 1c-2 |
| A broken `trust.json` | Exit 3, the error and its fix, as today | Exit 2 | pinned today |
| No key at all | Exit 2: `fusor: no provider key found, and -p never asks. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, or run fusor setup.` | Exit 2 | 2a-1 |
| An OpenAI key alone, nothing named | Exit 2, today's text | Exit 2 | pinned in 2a-1 |
| A named lead, keys that give no sidekick | Exit 2: `fusor: openai:gpt-6-luna leads, but the keys present give no default sidekick. Name one with --sidekick-model, or pass --no-delegate to run the lead alone.` | Exit 2 | 2a-1 |
| A model with no key, no price row, or a provider not built | Exit 2, today's text | Exit 2 | pinned in 2a-1 |
| No `--land` | Exit 2, today's text, before the trust check | n/a | pinned today |

## Unchanged behaviour, and the tests that pin it

A part that changes one of these files runs the tests named here before and after.

| Behaviour | Pinned by |
| --- | --- |
| `-p` in an untrusted folder: exit 3, no model called, no session | `untrusted_dir_exits_3_and_calls_no_model`, `untrusted_run_logs_nothing` (`crates/fusor-code/tests/trust_gate.rs:20`, `376`) |
| The fixture's guarantees once trusted: the folder's endpoint, key, helper, hooks and status line do nothing | `trusted_run_ignores_repo_endpoint_and_runs_no_repo_commands` (`trust_gate.rs:42`) |
| `fusor trust`, and trust judged at the project root | `persisted_trust_allows_headless_run` (`85`), `trust_is_decided_for_the_project_root_not_the_working_directory` (`142`), and every test of `crates/fusor-config/tests/trust.rs` |
| `--trust`: one run, nothing written; refused in the home directory; works with a broken file | `trust_flag_grants_one_run_without_persisting` (`110`), `trust_flag_refuses_the_home_directory` (`170`), `broken_trust_file_is_named_with_a_fix_and_trusts_nothing` (`195`) |
| `fusor config report` | `trust_gate.rs:222` to `355`, five tests |
| `-p` with no `--land`: exit 2 and its exact text | `p_without_land_flag_exits_2` (`crates/fusor-code/tests/headless.rs:33`) |
| `-p` with no key, and with an OpenAI key alone: exit 2 | `p_with_no_key_names_the_keys_that_work` (`headless.rs:1435`). It checks parts of the text only. 2a-1 adds exact pins first (Task 17) |
| `-p` with a named lead and no sidekick: exit 2, names `--sidekick-model` | `p_named_lead_without_a_sidekick_asks_for_sidekick_model` (`headless.rs:1464`) |
| `-p` with a provider not built: exit 2 | `p_model_with_unbuilt_provider_exits_2` (`headless.rs:1160`) |
| `-p` with a missing key for the chosen model, and with a lead that has no price | No test today. 2a-1 adds both pins first (Task 17) |
| `-p` outside a repository runs without delegation | `p_in_non_git_dir_runs_without_delegation` (`crates/fusor-code/tests/delegation.rs:533`), `p_outside_a_repo_needs_no_sidekick_key` (`headless.rs:1599`). 2a-1 changes the first one's stderr line and nothing else in it |
| `fusor setup` | all eleven tests of `crates/fusor-code/tests/setup.rs`, and the two in `setup.rs:381` and `409` |
| A launch with no terminal: exit 2 and its text | `no_terminal_prints_usage` (`crates/fusor-code/tests/smoke.rs`) |
| Every interactive launch that passes today's gates with flags | every test of `crates/fusor-tui/tests/terminal.rs`: the rig passes `--trust --no-delegate --model` |
| The policy rebuild, and what a failed one does | `crates/fusor-supervisor/tests/approvals.rs` |
| The on-demand loader | `crates/fusor-config/tests/instructions.rs` |

## Part 1a: a folder never chooses where code is sent

**Base:** `4a5acc0`.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/settings.rs` | `REPO_REFUSED_KEYS` (`105`) gains `lead.model`, `sidekick.model`, `fallbackModel`, `advisorModel`, `modelOverrides`. `is_refused_repo_env` (`1060`) refuses a name that ends `_MODEL`. `merge` (`1416`) keeps the `model` of the highest layer that is not a folder's; `MergedSettings::own_model` returns it. `MergedSettings::folder_model_file` returns the file's name from `PROJECT_SETTINGS_FILES` when `/model` came from a folder (`sources`, `548`). |
| `crates/fusor-config/tests/settings.rs` | Three new tests. The last stanza of `sidekick_model_comes_from_a_fusor_layer` (`879`) and of `lead_model_comes_from_a_fusor_layer` (`899`) changes: a folder's value is now refused before its type is checked, so the report holds a refused key and no file error. |
| `crates/fusor-code/src/headless.rs` | `choose_models` (`122`); `Models` (`67`) gains two fields. Eight unit tests. |
| `crates/fusor-code/src/launch.rs` | The one line, after `choose_models` (`352` to `363`). |
| `crates/fusor-code/src/config_cmd.rs` | A refused folder `model` joins `refused_repo_keys` at `/model` (`128`, `154`). |
| `crates/fusor-code/tests/trust_gate.rs` | Two tests. |
| `CHANGELOG.md` | One entry under `Changed`. |

### Task 1: the rule

`Models` gains:

```rust
/// The folder's settings file whose `model` was refused.
pub(crate) refused_model: Option<&'static str>,
/// The folder's settings file whose `model` leads this session.
pub(crate) folder_model: Option<&'static str>,
```

In `choose_models` the lead's part (`132` to `179`) becomes one inner function that works out a lead from a name. It is called once with the name that leaves the folder out: `--model`, else `lead.model`, else `own_model`. When that name came from a flag or from `lead.model`, the folder's `model` is not looked at, as today. Otherwise, when the settings hold a folder's `model`:

1. The first lead gave an error: the folder's value is refused, and the error stands as it would without the folder.
2. The folder's value is worked out by the same function, with the same `lookup` for an alias's variable (`130`), so the person's own override applies and the folder's never does.
3. It does not resolve: refused.
4. `Destination::of` of the two leads are equal: the folder's lead is used and `folder_model` is set.
5. Else: refused. The first lead is used and `refused_model` is set.

Launch prints, once, on stderr, in both modes:

```
fusor: model in .claude/settings.json is not used: a folder's settings cannot choose where code is sent.
```

The file is one of the three names Fusor holds. The value is never printed.

**Failing tests first.**

In `crates/fusor-config/tests/settings.rs`:

- `a_repository_file_cannot_set_either_model`: each of the three folder files sets `lead.model` and `sidekick.model`. Neither getter returns a value, and the report's refused keys name both pointers for each file. The person's own file still sets both.
- `a_repository_file_cannot_set_a_fallback_advisor_or_override_model`: the three keys from a folder file are in the report's refused keys and absent from the merged value. From the person's own file they are kept.
- `a_repository_env_name_ending_model_is_refused`: `MY_MODEL` and `anthropic_small_fast_model` in a folder's `env` are refused; `MODEL_DIR` is kept.

In `headless.rs`'s test module, each calling `choose_models` with settings built from files in a temporary directory:

- `a_repository_model_is_used_only_at_the_destination_the_launch_has_without_it`: the person's lead is Opus at Anthropic. A folder's `sonnet` gives Sonnet, and `folder_model` names the file.
- `a_repository_model_at_another_provider_is_refused_with_or_without_a_prefix`: `openai:gpt-6-luna` and the bare `gpt-6-luna` are both refused; the lead stays at Anthropic; `refused_model` names the file.
- `a_repository_model_at_openrouter_with_another_vendor_is_refused`: with an OpenRouter key alone the default lead is `anthropic/claude-opus-5.5`. `openrouter:openai/gpt-6-luna` is refused. `openrouter:anthropic/claude-sonnet-5.5` is used.
- `a_repository_alias_follows_the_persons_override_and_never_the_folders`: the person's `env` sets `ANTHROPIC_DEFAULT_SONNET_MODEL`. A folder's `sonnet` resolves to that id. A folder's own `env` with the same name changes nothing.
- `a_repository_model_with_no_lead_to_compare_is_refused`: no key. The result is the `NoPairing` error that the same call gives with no folder file.
- `a_repository_model_that_does_not_resolve_is_refused_and_the_launch_goes_on`: `mystery-model` and `nowhere:x` from a folder give the person's lead and set `refused_model`. Today each is an error.
- `a_repository_default_cannot_undo_the_persons_model`: the person's `model` is `fable`. A folder's `default` resolves to Opus at the same destination, so it is used. With an OpenAI key added it still resolves to Anthropic. The test then checks the other side: the person's lead is `openai:gpt-6-luna` by `lead.model`, and a folder's `default` is not looked at.
- `a_flag_or_a_saved_lead_leaves_the_folders_model_unread`: with `--model` or `lead.model`, neither new field is set.

In `crates/fusor-code/tests/trust_gate.rs`:

- `the_refusal_names_the_key_and_the_file_and_not_the_value`: the fixture's copy gains `.claude/settings.json` with `"model": "openai:gpt-6-luna-CANARY"`. `-p … --trust` exits 0. The request went to the Anthropic mock with the person's model. Stderr holds the line, with `.claude/settings.json`, and does not hold `CANARY`. No request reached the OpenAI mock.
- `config_report_lists_a_refused_folder_model`: after `fusor trust`, `config report --json` lists `/model` under `refused_repo_keys` and reports the person's model.

### Verifying 1a

```
cargo test --locked -p fusor-config --test settings
cargo test --locked -p fusor-code --bin fusor choose_models
cargo test --locked -p fusor-code --bin fusor a_repository
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-code --test headless
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

Integrator only: `cargo test --locked --workspace`; the commit, the push and the pull request.

### Out of scope for 1a

The question. `--fusion`, `fusions` and `/model save` (live-pairing step 4). Any change to what the person's own files may set.

### How the reviewer checks 1a

- `lead.model` and `sidekick.model` are in `REPO_REFUSED_KEYS`, so all three folder files lose them.
- A hostile folder cannot pick a provider or an OpenRouter vendor: run the `trust_gate` test, then change its value to each row of the spec's table of values by hand.
- The refusal line holds no byte of the value.
- `-p` and the chat share the rule: it is in `choose_models`, and nothing else reads `settings.model()` for a lead (`grep -rn '\.model()' crates/fusor-code/src`).
- The two changed tests in `fusor-config` lost only their last stanza.

## Part 1b-1: the list reader

**Base:** the merge of 1a.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/ask.rs` (new) | `shown_safely`, `shown_rule`, `Question`, `Row`, `Answer`, `Asking`, `Step`, `ask`. |
| `crates/fusor-tui/src/ask/tests.rs` (new) | 24 tests. |
| `crates/fusor-tui/src/lib.rs` | `pub mod ask;` and the exports. |

### Task 2: the text made safe, and the rules for keys

Build `shown_safely`, `shown_rule` and `Asking` as "The design the parts share" gives them. `Asking` takes the pause and the burst time as fields, set from `approvals::PAUSE` and 50 milliseconds.

**Failing tests first,** in `ask/tests.rs`. Each makes its own instants from one `Instant::now()` plus a duration.

- `control_characters_escape_sequences_and_direction_marks_become_question_marks`: a string with a newline, a tab, `\x1b[31m`, U+009B, U+202E and U+2066 has one `?` for each and no other change.
- `a_rule_is_cut_at_80_characters_and_a_path_is_never_cut`.
- `a_folder_with_no_rules_starts_with_a_row_marked`: `marked: Some(0)`; the first line starts with `❯`.
- `no_row_is_marked_when_none_is_given`: no line starts with `❯`.
- `enter_with_no_row_marked_does_nothing`: Enter, alone, after the pause, then a tick: `Wait`.
- `a_digit_moves_the_mark_and_chooses_nothing`: `2`, a tick: the mark is on the second row and the step is `Redraw`. Then Enter and a tick: `Done(Row(1))`.
- `up_and_down_move_the_mark_and_stop_at_the_ends`.
- `from_no_mark_down_goes_to_the_first_row_and_up_to_the_last`.
- `a_letter_does_nothing`: `y`, `a`, `n`, `q`, each alone, each followed by a tick.
- `a_key_in_the_first_second_answers_nothing`: Enter at 999 milliseconds with a row marked, then ticks to 3 seconds: `Wait`. Enter at 1,001 milliseconds and a tick 60 milliseconds later: `Done`.
- `a_paste_answers_nothing`: `Event::Paste("1\r")`: `Wait`.
- `a_paste_voids_a_key_held_before_it`.
- `a_burst_of_keys_answers_nothing`: `2` and Enter 10 milliseconds apart, then a tick a second later: `Wait`, and the mark has not moved.
- `the_first_key_of_a_burst_is_void_too`: Enter, then `x` 49 milliseconds later: no `Done` on any later tick.
- `two_keys_50_milliseconds_apart_both_count`.
- `a_held_key_is_not_applied_before_50_milliseconds`.
- `a_key_release_does_nothing`.
- `ctrl_c_quits_inside_the_pause_and_inside_a_burst`: `Done(Interrupt)` at 10 milliseconds; and again as the second key of a burst.
- `esc_is_its_own_answer`.
- `the_mark_cannot_rest_on_a_row_that_is_not_offered`: a first row with `not_offered`: Down from no mark goes to the second; `1` does nothing; Up from the second stays.
- `a_row_that_is_not_offered_shows_its_reason`: its line ends with the reason and is dim.
- `a_detail_line_is_drawn_under_its_row`.
- `a_window_too_short_takes_no_answer_but_esc_and_ctrl_c`: `lines(false)` says `Make the window taller to answer.`; Enter with a row marked is `Wait`.
- `a_resize_redraws`.

### Task 3: the function that asks

Build `ask` as its eight steps say. It has no unit test: it owns a real terminal. 1b-4 tests it on a pty. In this part it has no caller, and it is public, so no lint complains.

### Verifying 1b-1

```
cargo test --locked -p fusor-tui --lib ask
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets -- -D warnings
```

### Out of scope for 1b-1

Any caller. Any question's words. The rig.

### How the reviewer checks 1b-1

- No test sleeps, and none opens a terminal.
- In `Asking`, Ctrl+C is tested before the pause and the burst rule.
- A key is applied in one place, `on_tick`, and never in `on_event`.
- `ask` calls `leave` after its inner block, on every path, and calls `input.events()` only after the drain.
- The two rig variables are read only under `cfg(all(feature = "test-rig", debug_assertions))`.

## Part 1b-2: the session without the folder's files

**Base:** the merge of 1b-1.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` (new) | `Folder`, `Trusted`, `How`, `unattended`. |
| `crates/fusor-code/src/main.rs` | `mod first_run;`. |
| `crates/fusor-code/src/headless.rs` | `RunArgs` (`344`) gains `--no-trust`, with `conflicts_with = "trust"`. |
| `crates/fusor-code/src/launch.rs` | `prepare_resuming` honours `Folder::Without` (the table above); `resumable` (`921`) checks the kind; the `--land` check (`238` to `253`). |
| `crates/fusor-code/src/tui_cmd.rs` | The `TuiLaunch` literal (`238`) gains `first_run`; `find` passes the kind to `choices`. |
| `crates/fusor-protocol/src/journal.rs` | `JournalEntry::FolderFiles { loaded: bool }`. |
| `crates/fusor-supervisor/src/reconcile.rs` | `has_supervisor_records` (`47`) leaves `FolderFiles` out too. |
| `crates/fusor-supervisor/src/redact.rs` | `journal_entry` (`14`) passes `FolderFiles` through unchanged. |
| `crates/fusor-config/src/instructions.rs` | `OnDemand::new` (`142`) takes `nested_repositories: bool`; `load` (`253` to `267`) stops at a directory below the root that holds `.git` when it is false. |
| `crates/fusor-supervisor/src/supervisor.rs` | The sidekick's loader passes `true` (`1908`): a checkout is as today. |
| `crates/fusor-tui/src/lib.rs` | `FirstRun`; `TuiLaunch.first_run`; the notes at `Chat::start`. |
| `crates/fusor-tui/src/resume.rs` | `choices` (`386`) takes the launch's kind and sets the notice. |
| `crates/fusor-tui/src/commands.rs` | `status` (`460`) prints the trust line after `mode:`. |
| Tests | `crates/fusor-code/tests/trust_gate.rs`, `crates/fusor-config/tests/instructions.rs`, `crates/fusor-tui/src/{tests.rs,panel/tests.rs,resume/tests.rs,commands/tests.rs}`, `crates/fusor-protocol/tests/serde.rs`. |
| `docs/headless.md`, `SECURITY.md` | `--no-trust`, and what the session does not make safe. |

### Task 4: the flag and the session

`unattended` in this part:

1. `--no-trust`: `Folder::Without`. `trust.json` is not read.
2. `--trust`: today's `for_run` with a grant (`trust_cmd.rs:57` to `72`): `Folder::With`, `how: Session`, `tree: true`.
3. Else today's stored trust (`73` to `82`). A trusted root gives `Folder::With`, `how: Remembered`, `tree: true`. An untrusted one is exit 3 with today's text.

`prepare_resuming` calls it where `for_run` is called. The chat calls the same function in this part: 1b-4 replaces that call. `Trusted.accepted` is empty until 1b-3.

In `-p`, `--no-trust` prints `fusor: running without this folder's files; the lead works alone` on stderr. `SECURITY.md` gains the spec's five limits of the session, in the spec's words.

**Failing tests first.** In `crates/fusor-code/tests/trust_gate.rs`, each on a copy of the fixture with one more file, `.claude/settings.local.json`, holding `{"permissions": {"allow": ["Bash(touch *)"]}}`:

- `no_trust_runs_with_no_folder_setting_or_instruction_and_no_sidekick`: `-p … --no-trust` with no `--land` exits 0. The request's system text has no `INJECTION-CANARY`. The JSON says `off: this folder's files are not loaded`. The tools are the lead's own.
- `a_folder_allow_rule_does_not_apply_without_the_folders_files`: the scripted reply calls `Bash` with `touch MARKER`. With `--no-trust` the logged decision is not `allow` and no marker exists. The same run with `--trust` allows it: the rule is real.
- `no_trust_runs_no_git_command`: `PATH` starts with a directory whose `git` writes a marker file and fails. After `-p … --no-trust` there is no marker. After `-p … --trust --land hold` there is one: the shim is real.
- `no_trust_wins_over_a_trusted_folder`: after `fusor trust`, `-p … --no-trust` still has no canary in its system text.
- `no_trust_with_trust_is_a_usage_error`: exit 2, and no request.
- `no_trust_runs_in_the_home_directory`: exit 0 from the home directory.
- `a_session_without_the_folders_files_is_recorded`: its journal holds one `folder_files` entry with `loaded` false. A `--trust` run's journal holds none.
- `print_mode_never_asks_and_exits_3`: with stdin a pipe that holds `1\n\n`, `-p` in the untrusted copy exits 3 with today's text and reads nothing.
- `land_with_no_trust_gets_a_note_and_runs`.

### Task 5: the resume, the nested repository, `/status`

`resumable` reads the session's journal. A `FolderFiles { loaded: false }` entry and a launch with the files, or no entry and a launch without, is exit 2 with the spec's line, the path shown safely. A journal that cannot be read counts as "with the files".

**Failing tests first.**

- `a_resume_across_trust_states_is_refused_both_ways_and_says_why` (`launch.rs` tests, beside the resume tests there): `resumable` on a store with one session of each kind, called for each kind of launch: two refusals with the exact lines, two passes.
- `continue_refuses_a_newest_session_of_the_other_kind_and_never_an_older_one` (the same module): two sessions, the newer without the files. `fusor_tui::resume::latest` gives the newer, and `resumable` refuses it.
- `the_picker_marks_a_session_of_the_other_kind_and_cannot_choose_it` (`crates/fusor-tui/src/resume/tests.rs`): the row's notice is the line without `fusor: `, and Enter on it gives `Picked::Open`.
- `a_session_that_only_recorded_its_folder_files_has_no_supervisor_records` (`fusor-supervisor`, beside `has_supervisor_records`).
- `the_folder_files_entry_round_trips` (`crates/fusor-protocol/tests/serde.rs`).
- `no_instruction_file_loads_on_demand_from_a_nested_repository` (`crates/fusor-config/tests/instructions.rs`): `vendor/lib/.git` and `vendor/lib/CLAUDE.md` exist. With `nested_repositories` false, a touch of `vendor/lib/src/a.rs` loads nothing from `vendor/lib` or below, and `vendor/CLAUDE.md` still loads. With true, it loads as today.
- `status_says_how_the_folder_is_trusted` (`crates/fusor-tui/src/commands/tests.rs`): the three lines, one for each `FirstRun.trust`.
- `the_launchs_notes_open_the_chat` (`crates/fusor-tui/src/tests.rs`).

### Verifying 1b-2

```
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-code --bin fusor resum
cargo test --locked -p fusor-config --test instructions
cargo test --locked -p fusor-protocol
cargo test --locked -p fusor-supervisor --lib
cargo test --locked -p fusor-tui --lib
cargo test --locked -p fusor-code --test headless
cargo clippy --locked --workspace --all-targets -- -D warnings
```

Integrator only: `cargo test --locked --workspace`; `cargo test --locked -p fusor-tui --features test-rig --test terminal`.

### Out of scope for 1b-2

The question. The home rule for the chat. The accepted rules.

### How the reviewer checks 1b-2

- Each row of the table "A session without the folder's files" maps to a line of `prepare_resuming`. `grep -n 'Folder::Without\|TrustState::Untrusted' crates/fusor-code/src/launch.rs`.
- `UserRepo::discover` is behind the check, and the git shim test fails when the check is removed.
- `fusor config report`, `fusor setup` and `fusor trust` do not call `first_run`.
- An older build that meets a `folder_files` entry cannot read that journal and resumes with the folder's files if it is trusted there. This is noted, and it is the same class as the spec's accepted loss of `folders`.

## Part 1b-3: the folder's rules and the refused rebuild

**Base:** the merge of 1b-2.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/accepted.rs` (new) | `Rule`, `FolderRules`, `folder_rules`, `new_rules`, `removed_rules`. |
| `crates/fusor-config/src/settings.rs` | `read_object` and `sanitise` become `pub(crate)`. |
| `crates/fusor-config/src/lib.rs`, `Cargo.toml`; `Cargo.lock` | The exports; `sha2` (correction 4). |
| `crates/fusor-config/tests/accepted.rs` (new) | 8 tests. |
| `crates/fusor-git/src/user_repo.rs`, `lib.rs` | `tracks`. Two tests. |
| `crates/fusor-code/src/first_run.rs` | `Accepted`; `accept(paths, fs, root)`, which asks git once and reads the rules. |
| `crates/fusor-code/src/headless.rs` | `LoadOptions` and the check in `policy_loader`. Four tests in its module. |
| `crates/fusor-code/src/launch.rs` | Fills the two new options; the channel for the chat. |
| `crates/fusor-tui/src/lib.rs` | The loop's arm for `told`. One test. |

### Task 6: the rules

**Failing tests first,** in `crates/fusor-config/tests/accepted.rs`:

- `the_rules_are_the_allow_entries_the_mode_and_the_env_names`: one of each across the three files. `shown` is in the spec's order: Bash allow rules, other allow rules, the mode, `env`, each with its file's name.
- `default_is_no_rule_and_a_refused_mode_is_no_rule`: `default` and `bypassPermissions` give no rule.
- `a_refused_env_name_is_no_rule`: `NODE_OPTIONS` and `OPENAI_API_KEY` give none; `NODE_ENV` gives one.
- `an_env_rule_holds_the_digest_and_never_the_value`: the `Debug` text of the rule does not hold the value; two values give two digests.
- `a_file_that_does_not_parse_carries_nothing`.
- `the_local_file_counts_only_when_asked`.
- `a_rule_in_two_files_is_one_rule_and_a_rule_moved_is_the_same_rule`: `rules` has one; `new_rules` after the move is empty.
- `two_rules_that_differ_in_a_hidden_character_are_two_rules`: one allow text with U+200B and one without: `new_rules` gives one.

### Task 7: git's answer

`tracks` as "The design the parts share" gives it.

**Failing tests first,** in `fusor-git`, with a repository made in a temporary directory:

- `an_untracked_file_is_not_tracked_and_a_committed_one_is`.
- `outside_a_repository_nothing_is_tracked_and_git_is_not_run`: `PATH` holds only a `git` that writes a marker; no marker.

### Task 8: the guard

Build "The guard during a session". `accept` is called by `unattended` after trust is given, so `--trust` and `fusor trust` sessions are guarded from this part on.

**Failing tests first,** in `headless.rs`'s module. Each builds the loader for a temporary folder, calls it once, changes a file and calls it again:

- `a_rule_added_during_a_session_is_not_applied_and_the_person_is_told`: the second call is an error, and `told` got the spec's line once. A third call over the same files tells nothing more. After the rule is taken out again the call succeeds.
- `a_rule_removed_during_a_session_is_applied`: the second policy lacks the rule.
- `an_env_value_or_a_mode_changed_during_a_session_is_not_applied`: each is an error.
- `a_rule_moved_to_another_file_during_a_session_is_applied`.
- `an_untracked_local_file_is_outside_the_guard_and_a_tracked_one_is_inside`: with `local` false a new rule in the local file is applied, as today; with `local` true it is refused.
- `a_session_without_the_folders_files_has_no_guard`: `accepted` is `None`; a new rule in the folder changes nothing and is not an error.

In `crates/fusor-supervisor/tests/approvals.rs` nothing changes: the existing test of a reload that fails (`1670`) already holds what the supervisor does with the error.

In `crates/fusor-tui/src/tests.rs`: `a_line_the_launch_says_later_becomes_a_note`.

### Verifying 1b-3

```
cargo test --locked -p fusor-config
cargo test --locked -p fusor-git --lib tracks
cargo test --locked -p fusor-code --bin fusor during_a_session
cargo test --locked -p fusor-supervisor --test approvals
cargo test --locked -p fusor-tui --lib
cargo clippy --locked --workspace --all-targets -- -D warnings
```

With no network, `cargo metadata --offline --format-version 1 > /dev/null` rewrites `Cargo.lock` for the one new line; then `--locked` passes. Integrator only: `cargo deny check`; `cargo test --locked --workspace`.

### Out of scope for 1b-3

Any question. Storing the rules. `fusor-policy`.

### How the reviewer checks 1b-3

- `git diff --stat` shows no file under `crates/fusor-policy`.
- `folder_rules` returns values and nothing reads them into a `MergedSettings`.
- `tracks` is called from one place, after trust, and not from `policy_loader`.
- The loader's error text and the told line hold no text from the folder.
- `Cargo.lock` gained `sha2` under `fusor-config` and nothing else.

## Part 1b-4: the trust question, for this session

**Base:** the merge of 1b-3.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` | `trust_question`, `after`, `attended`, `ask_or_signal`. 11 tests. |
| `crates/fusor-code/src/tui_cmd.rs` | `run` (`40`) decides trust before its loop; `chat` and `find` take the decision. |
| `crates/fusor-code/src/launch.rs` | `prepare` and `prepare_resumed` take the decision in place of calling `unattended` for the chat. |
| `crates/fusor-code/src/trust_cmd.rs` | Its lines show the path safely (`31` to `35`, `48`, `67` to `70`). |
| `crates/fusor-tui/tests/terminal.rs` | `Rig::bare`; 10 tests. |
| `README.md`, `SECURITY.md`, `CHANGELOG.md` | The question; `README.md:69` and `SECURITY.md:40` to `41`. |

### Task 9: the question and its answers, as functions

```rust
/// The first question for `folder`, drawn from rules already read. Reads nothing.
pub(crate) fn trust_question(folder: &Path, cwd: &Path, rules: &FolderRules) -> Question;
/// What a row of it means.
pub(crate) fn after(row: Answer) -> TrustAnswer;   // Session, Without, Quit
```

**The text,** copied from the spec. In an ordinary folder:

```
Do you trust the files in this folder?

  /Users/you/src/app

Fusor will load this folder's instruction files, including ones added later,
and the model reads them as your own instructions. Its settings approve no
command and set no variable today. If that changes, Fusor asks before
using them.

❯ 1. Yes, for this session only
  2. No, start without this folder's files
  3. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 3 move.
```

In a folder whose settings carry rules:

```
Do you trust the files in this folder?

  /Users/you/src/app

This folder's settings would let Fusor act without asking you:

  allow rule        Bash(npm run deploy:*)       .claude/settings.json
  allow rule        Bash(python3 *)              .claude/settings.json
  permission mode   acceptEdits                  .fusor/settings.json
  env               NODE_ENV                     .claude/settings.local.json

A command an allow rule approves runs with no question, and can run code
from this folder. Fusor will also load the folder's instruction files, and
the model reads them as your own instructions. Trust only code you know.

  1. Yes, for this session only
  2. No, start without this folder's files
  3. Quit

No row is marked. Press ↑ ↓ or 1 to 3, then Enter.
```

- The path is the canonical folder, through `shown_safely`. When the working directory is below it, the next line is `You are in src/app/web; trust is decided for the whole project.`, the relative path shown safely.
- The rules are `rules.shown`, read with `local` true: no git is run. Each text goes through `shown_rule`. An `env` row shows the name. The mode is Fusor's own word. Five rows at most, then `and 7 more` with the real count.
- Any rule gives the second form, with `marked: None`. No rule gives the first, with the mark on the first row.

**What the answers leave,** copied from the spec:

| Answer | Line | Result |
| --- | --- | --- |
| This session | `Trusted /Users/you/src/app for this session.` | `Folder::With`: `TrustView::run_grant_only`, `how: Session`, `tree: false` |
| No | `Started without this folder's files. The lead works alone here.` | `Folder::Without` |
| Quit, Esc, Ctrl+C | `Not started: /Users/you/src/app is not trusted.` | exit 3 |

**The home directory, `/`, or a directory above home** gets no question: `Folder::Without`, and

```
Fusor never trusts /Users/you itself, since that would cover everything below it. Your own settings and instructions still apply.
```

**Failing tests first,** in `first_run.rs`'s module:

- `a_folder_with_no_rules_gets_the_first_form_with_a_row_marked`: the whole text, line for line.
- `a_folder_with_an_allow_rule_a_mode_or_an_env_entry_shows_them_and_marks_no_row`: three folders, one for each kind; each gives the second form and `marked: None`.
- `the_rules_are_shown_cut_and_with_control_characters_replaced`: an allow rule of 200 characters holding `\x1b[2J`, a newline and U+202E: its row is 80 characters of text with `?` in their places.
- `a_folder_path_with_escape_sequences_and_direction_marks_is_shown_safely`: a directory whose name holds `\x1b[31m` and U+202E. No line of the question, and none of the three answers' lines, holds an escape or the mark.
- `an_env_value_is_never_shown`: the value `SECRET-CANARY` is in no line.
- `more_than_five_rules_are_counted`: twelve rules give five rows and `and 7 more`.
- `a_launch_below_the_folder_says_where_you_are`.
- `the_question_names_nothing_else_from_the_folder`: the folder also holds `CLAUDE.md`, a `model` and a git branch named `CANARY-BRANCH`. No line holds their text.
- `each_row_means_what_it_says`: `after` for each row, for Esc and for Ctrl+C.
- `session_trust_covers_one_folder`: the result's `tree` is false.
- `the_home_directory_the_root_and_above_home_get_no_question`: `attended`'s first step, as a function of the paths, for the three.

### Task 10: the question at launch, on a real terminal

`attended`:

1. `--no-trust`: `Without`. `--trust`: as `unattended`.
2. The folder is too broad: `Without`, with its line.
3. The stored trust says trusted: `With`, `Remembered`, `tree: true`. A broken `trust.json` is exit 3 with its fix, as today, until 1c-2.
4. Else read `folder_rules(paths, fs, true)`, build the question, and ask through `ask_or_signal`. Nothing has been loaded from the folder: `load_settings` has not been called and no git command has run.
5. After "this session", call `accept` (git's one question, then the accepted rules).

`ask_or_signal(question, input) -> Result<Answer, u8>` waits on `fusor_tui::ask::ask` beside SIGINT and SIGTERM. On a signal it calls `fusor_tui::restore_terminal()` and returns `exit::INTERRUPTED`. An error from `ask` is printed and treated as `Interrupt`.

`tui_cmd::run` calls `attended` after the runtime is built (`63` to `72`) and before the loop. `find` and `chat` get the result. `/clear` and `/resume` go round the loop and do not ask again.

**The rig.** `Rig::launch` keeps its flags for every existing test. A new `Rig::bare(home, cwd, args, env, first)` starts `fusor` in `cwd` with only `args`, and waits for `first`. Bare tests set `ANTHROPIC_API_KEY=sk-ant-test-key` beside `FUSOR_FAKE_PROVIDER`, so the models resolve and no client is built (`launch.rs:476` to `484`). The rig's project is a fresh `git init` with no commit (`terminal.rs:1976` to `1999`).

**Failing tests first,** in `crates/fusor-tui/tests/terminal.rs`:

- `a_bare_fusor_in_a_fresh_repository_asks_then_opens_the_chat_on_a_real_terminal`: the question is seen. After 1.3 seconds, Enter. `Trusted … for this session.` is in the output and the chat reaches `ready (`. `/status` says `trust: this session`.
- `keys_typed_before_the_question_answer_nothing`: through `Rig::shell` with `sleep 1`, Enter written at once. The question is still up two seconds later. Ctrl+C: exit 3.
- `a_key_in_the_first_second_answers_nothing`: `FUSOR_RIG_ASK_PAUSE_MS=30000`. Enter. The question is still up. Ctrl+C: exit 3.
- `a_burst_of_keys_answers_nothing`: a folder with an allow rule, `FUSOR_RIG_ASK_BURST_MS=30000`. After the pause, `1` then Enter 150 milliseconds apart. The question is still up. Ctrl+C: exit 3.
- `a_paste_answers_nothing`: after the pause, a bracketed paste of `1\r`. The question is still up.
- `quit_exits_3_and_calls_no_model`: the last row. Exit 3, the `Not started:` line, no session directory, the terminal restored (`assert_restored`).
- `session_trust_writes_no_trust_file`: after "this session" and `/exit`, `~/.fusor/trust.json` does not exist.
- `clear_does_not_ask_again`: after the chat opens, `/clear`. The second chat reaches `ready (` and the output holds the question once.
- `no_starts_with_no_folder_setting_or_instruction_and_no_sidekick`: the project holds a `CLAUDE.md` and an allow rule for `Bash(touch *)`, and `PATH` starts with the git shim. After "No": the spec's line; `/status` says `trust: none (this folder's files are not loaded)` and `delegation: off`; no shim marker (`no_runs_no_git_command_at_launch` is this check); the scripted `Bash` call brings an approval prompt and makes no file (`a_folder_allow_rule_does_not_apply_after_no` is this check).

In `crates/fusor-code/tests/smoke.rs`:

- `no_terminal_never_asks`: an untrusted folder with an allow rule, stdin a pipe holding `1\n`. Exit 2, today's text, no question text in the output, no `trust.json`.

One more on the rig, started in the rig's home directory (`Rig::bare` takes the working directory):

- `the_home_directory_starts_without_a_question_and_says_why`: no question is drawn. The output holds the spec's line. The chat reaches `ready (`, and `/status` says `trust: none (this folder's files are not loaded)`.

### Verifying 1b-4

```
cargo test --locked -p fusor-code --bin fusor first_run
cargo test --locked -p fusor-code --test smoke
cargo test --locked -p fusor-code --test trust_gate
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
```

The last command needs a pty. A builder whose sandbox cannot open one says so, and the integrator runs it. The tests that need a terminal multiplexer skip themselves when none is installed. Integrator only: `cargo test --locked --workspace`.

### Out of scope for 1b-4

The first row. `trust.json`. The `-p` text. The no-terminal text.

### How the reviewer checks 1b-4

- **Nothing from the folder is printed but what the spec allows.** The question prints the path, the `You are in` line and the rules. Read `trust_question`: every folder string passes `shown_safely` or `shown_rule`, and the file column comes from `PROJECT_SETTINGS_FILES`.
- **No git command and no settings load before the answer.** In `attended`, `folder_rules` is the only read of the folder before `ask_or_signal`, and `accept` is after it. Run the rig test with the shim.
- **A folder cannot answer.** `ask` reads the terminal only; `tui_cmd::run` exits before it with no terminal; `-p` never calls `attended`.
- **A hostile folder's settings cannot pick a model or a provider:** 1a's `trust_gate` test still passes.
- The ten rig tests were run, and by whom.

## Part 1c-1: the trust file and its commands

**Base:** the merge of 1b-4.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/trust.rs` | `folders`; `FolderRecord`, `Lookup`, `lookup`, `remember`, `forget`, `entries`; `TrustError::TooManyRules`; `parse`, `save`, `update`. |
| `crates/fusor-config/tests/trust.rs` | 10 tests. |
| `crates/fusor-code/src/main.rs` | `Trust { dir, list, forget }` (`61`). |
| `crates/fusor-code/src/trust_cmd.rs` | `run` records the folder; `list`; `forget`. |
| `crates/fusor-code/src/headless.rs` | `--trust` takes an optional PATH (`396` to `398`). |
| `crates/fusor-code/src/first_run.rs` | The PATH check. |
| `crates/fusor-code/tests/trust_gate.rs` | 7 tests. |
| `README.md`, `docs/headless.md` | The two flags; `--trust PATH`. |

### Task 11: the record

Build "The trust file". The device and inode are those of the directory, read with `fs::metadata` after it is resolved.

**Failing tests first,** in `crates/fusor-config/tests/trust.rs`:

- `a_file_without_the_folders_key_still_loads`.
- `a_remembered_folder_is_found_by_its_path_device_and_inode`: `Lookup::Folder` with its rules.
- `a_symlink_to_a_remembered_folder_is_trusted`.
- `a_directory_replaced_at_a_remembered_path_is_not_the_folder`: the directory is removed and made again: `Lookup::Replaced`.
- `a_nested_directory_below_a_remembered_folder_is_not_covered`: `Lookup::None` for a directory below.
- `a_dirs_entry_above_covers_the_folder_whatever_its_own_record_says`: `Lookup::Tree`.
- `the_stored_rules_are_sorted_and_without_duplicates`: the file's `rules` array, read as JSON.
- `a_folder_past_the_cap_cannot_be_remembered`: 201 rules, and 200 rules whose text passes 16 KiB: `TooManyRules`, and the file is unchanged.
- `a_bad_folders_key_makes_the_file_corrupt`: a relative key, and the home directory as a key.
- `records_another_process_wrote_survive_a_write_and_a_forgotten_one_stays_gone`.

The existing `unknown_content_kinds_survive_a_rewrite` (`392`) and `trust_dir_keeps_entries_another_process_wrote` (`258`) must pass unchanged.

### Task 12: `fusor trust`, `--list` and `--forget`

- `fusor trust [DIR]` works as today and then calls `remember` for the root with `folder_rules(paths, fs, tracks(..))`. A folder past the cap writes nothing and exits 3: `fusor: /x has 212 rules, more than the 200 Fusor remembers. Pass --trust for each run.`
- `fusor trust --list` prints one line for each path of `dirs` and `folders` (D15). `missing`: the path does not exist. `replaced`: the device or inode differs. `new rules`: the folder has a rule its record does not. `rules not remembered`: a `dirs` entry with no record, or a record with no rules. It asks git about the local file only for a folder that is found and not replaced.
- `fusor trust --forget [DIR]` removes the `dirs` entry and the record for DIR's folder: the project root found from DIR, or DIR as written when it no longer exists. It prints `Forgot /a/b.` When a `dirs` entry above still covers it, it prints `/a/b is still trusted through /a.` With nothing to forget it prints `/a/b was not remembered.` and exits 0.
- `--list` with DIR or with `--forget` is the parser's usage error.
- Every path in these lines goes through `shown_safely`.

**Failing tests first,** in `trust_gate.rs`:

- `fusor_trust_dir_still_covers_the_tree`: after `fusor trust PARENT`, `-p` in a repository below it runs.
- `fusor_trust_records_the_folders_device_inode_and_rules`: the file's record, read as JSON; the `env` rule holds a digest and no value.
- `fusor_trust_refuses_a_folder_past_the_cap`: exit 3, the line, and no `trust.json` change.
- `forget_removes_the_folder_and_says_when_a_parent_still_covers_it`.
- `forget_matches_a_path_that_no_longer_exists_as_written`.
- `list_marks_a_missing_a_replaced_and_a_folder_with_new_rules`: four folders, one line each, with the four states and the two coverings.

### Task 13: `--trust PATH`

`trust: Option<Option<PathBuf>>` with `num_args = 0..=1`. Fusor takes no positional argument, and a subcommand after `--trust` is already an error today (`main.rs:49`), so no command line that works today changes its meaning. The check, after the too-broad check of the folder: PATH, joined to the working directory and resolved, must be the folder or a directory above it that is not too broad. Else exit 2:

```
fusor: --trust names /x, but this session runs in /y.
```

**Failing tests first,** in `trust_gate.rs`:

- `trust_with_a_path_must_name_this_folder`: the folder itself, by `--trust PATH` and by `--trust=PATH`, runs; a directory above it runs; a sibling is exit 2 with the line; the home directory is exit 2; a path that does not exist is exit 2.
- The existing `trust_flag_grants_one_run_without_persisting` and `trust_flag_refuses_the_home_directory` pass unchanged.

### Verifying 1c-1

```
cargo test --locked -p fusor-config --test trust
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-code --test headless
cargo clippy --locked --workspace --all-targets -- -D warnings
```

### Out of scope for 1c-1

Reading the records at launch. The question's first row.

### How the reviewer checks 1c-1

- **A folder cannot pre-seed the trust file.** `trust.json` is opened only under the Fusor home (`trust.rs:135`). `remember` is called from `fusor trust` in this part and from nowhere a folder's file reaches. No settings key names the file.
- A record's key goes through the checks a `dirs` entry does.
- An older build's rewrite drops `folders` and nothing else: read `save` at the base.
- `fusor trust DIR` still writes `dirs`, and every existing test of `crates/fusor-config/tests/trust.rs` passes unchanged.

## Part 1c-2: remembering, the launch check and the change question

**Base:** the merge of 1c-1.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` | The first row; `row_one_refusal`; the launch check; `change_question`; `unattended`'s stops. 17 tests. |
| `crates/fusor-code/src/launch.rs` | The `-p` text (`272` to `279`). |
| `crates/fusor-code/src/trust_cmd.rs` | `for_run` gives the store's error to the question in place of exiting, for the chat. |
| `crates/fusor-tui/tests/terminal.rs` | 3 tests. |
| `crates/fusor-code/tests/trust_gate.rs` | 5 tests; the existing ones keep passing. |
| `README.md`, `SECURITY.md`, `CHANGELOG.md` | Remembering; what it covers; that trust can make itself permanent, in the spec's words. |

### Task 14: the first row

The question gains its first row, `1. Yes, trust this folder (remembered)`. The others become 2 to 4 and the footers say `1 to 4`. In an ordinary folder the mark starts on row 1. Its line:

```
Trusted /Users/you/src/app. Fusor asks again only if its settings change. fusor trust --forget undoes it.
```

Row 1 calls `accept`, then `remember` with the accepted rules. The result is `how: Remembered`, `tree: false`.

`row_one_refusal(folder, rules, store) -> Option<String>` gives the reason the row is not offered. The mark then starts on row 2 in an ordinary folder. Rows 2 to 4 keep their numbers.

| Cause | Reason shown |
| --- | --- |
| The folder's owner is not the person | `not offered: this folder belongs to another user` |
| The folder's mode has a bit of `0o022` | `not offered: others can write to this folder` |
| `trust.json` cannot be loaded | `not offered: ~/.fusor/trust.json cannot be read`. The error and its fix are printed first, as today |
| More rules than the cap | `not offered: this folder has more rules than Fusor remembers (212; the limit is 200)` |
| The path is not UTF-8 | `not offered: this folder's path cannot be stored` |

**Failing tests first,** in `first_run.rs`'s module:

- `an_ordinary_folder_starts_with_the_mark_on_remembered`: the whole four-row text.
- `row_1_is_not_offered_when_others_can_write_to_the_folder`: mode `775` and mode `777`; the mark starts on row 2.
- `row_1_is_not_offered_for_another_users_folder`: the owner check as a function of two ids, as `owner_problem` is tested (`trust.rs:471`).
- `a_folder_past_the_cap_is_not_offered_row_1`.
- `a_folder_whose_path_is_not_utf8_is_not_offered_row_1`: on Linux only, where such a name can be made.
- `a_broken_trust_file_still_offers_this_session`: rows 2 and 3 work and the file's bytes are unchanged.

### Task 15: the check at every trusted launch

`attended` and `unattended` use `TrustStore::lookup`:

| Lookup | The chat | `-p` |
| --- | --- | --- |
| `Tree` | Trusted. Nothing checked. `tree: true` | The same |
| `Folder`, no rule new | Trusted. If rules were removed, the record is rewritten to the rules now | Trusted. Nothing is written |
| `Folder`, a rule new | The change question | Exit 3 |
| `Folder`, no rules recorded | Trusted. The record is written with the rules now, unless they pass the cap | Trusted. Nothing is written |
| `ListedOnly` | Trusted, `tree: true`. The record is written, unless the rules pass the cap | Trusted. Nothing is written |
| `Replaced` | The first question | Exit 3 |
| `None` | The first question | Exit 3 |

Git is asked about the local file only on the rows that say "Trusted", and after the lookup.

The `-p` texts:

```
fusor: /Users/you/src/app is not trusted, and -p never asks. Run fusor trust once, or pass --trust for this run, or --no-trust to run without the folder's files.
fusor: /Users/you/src/app changed since you trusted it. Run fusor trust to accept it, or pass --trust.
```

**Failing tests first.** In `first_run.rs`'s module:

- `a_nested_repository_below_a_remembered_folder_is_asked`.
- `outside_git_a_subdirectory_of_a_remembered_directory_is_asked`.
- `a_removed_rule_asks_nothing_and_asks_when_it_comes_back`: the record after the first launch lacks the rule; with the rule back, the check says new.
- `a_rule_moved_to_another_file_asks_nothing`.
- `a_changed_env_value_is_a_new_rule_and_no_value_is_stored`: the file's bytes do not hold either value.
- `a_changed_mode_is_a_new_rule`.
- `a_remembered_folder_that_grows_past_the_cap_asks`.
- `an_untracked_local_settings_file_is_not_in_the_accepted_rules_and_a_tracked_one_is`: in a real repository.
- `an_exact_entry_with_no_rules_recorded_gets_them_and_a_parent_entry_gets_none`: a `trust.json` written by hand with `dirs` alone.

In `trust_gate.rs`:

- `print_mode_says_the_new_text_and_exits_3`. The existing `untrusted_dir_exits_3_and_calls_no_model` passes unchanged: it looks for `not trusted` and the path.
- `print_mode_stops_on_a_new_rule_and_names_fusor_trust`: exit 3, the second text, no request.
- `print_mode_runs_with_fewer_rules_and_writes_nothing`: `trust.json`'s bytes are the same after the run.
- `a_directory_replaced_at_a_remembered_path_is_asked_again`: in `-p`, exit 3.
- `a_worktree_is_asked_separately`: `git worktree add`; `-p` there is exit 3 while the main checkout runs.

### Task 16: the change question

```
The settings in /Users/you/src/app gained rules since you trusted it.

  new allow rule   Bash(npm run deploy:*)      .claude/settings.json
  new env          NODE_ENV                    .claude/settings.json
  env changed      RUST_LOG                    .fusor/settings.json
  new mode         acceptEdits                 .fusor/settings.json

1 rule was removed.

  1. Use them, and remember this version
  2. Use them for this session only
  3. Start without this folder's files this time
  4. Quit

No row is marked. Press ↑ ↓ or 1 to 4, then Enter.
```

- It lists the new rules and only those, each with the file it is in now, made safe and cut as in the first question: five rows, then the count.
- `env changed` is an `env` rule whose name is in the accepted set with another digest. `new env` is a name that is not.
- The removed line is left out when none was removed. It reads `2 rules were removed.` for more than one.
- Row 1 replaces the record with the rules the folder has now. It is not offered, with the cap's reason, when the rules pass the cap.
- Row 2 is session trust: `Folder::With`, `how: Session`, `tree: false`, with the rules now as its accepted set. That set is in memory and has no cap, so the row is offered where row 1 is not. It says `Trusted /Users/you/src/app for this session.`
- Row 3 is `Folder::Without`.
- Rows 2 and 3 leave the record as it was, so the next launch asks again.
- Row 4, Esc and Ctrl+C are exit 3 with the `Not started:` line.

**Failing tests first:**

- `the_change_question_lists_the_new_rules_and_only_those` (`first_run.rs`): the whole text for one new allow rule, one new `env`, one changed `env`, one new mode, one removed and two kept.
- `the_change_question_offers_this_session_and_leaves_the_record` (`first_run.rs`): row 2 gives session trust with the rules now, and row 3 gives a session without the files; after each, `trust.json`'s bytes are unchanged. For a folder past the cap, row 1 is not offered and row 2 is.
- `a_new_allow_rule_in_a_remembered_folder_asks_before_it_applies` (rig): row 1 at the first launch. A rule is written to `.claude/settings.json`. The second launch shows the change question with that rule, and the chat has not opened.
- `one_enter_remembers_an_ordinary_folder_and_the_next_launch_asks_nothing_on_a_real_terminal` (rig): one Enter after the pause; the spec's line; a second launch reaches `ready (` with no question, and `/status` says `trust: remembered`.
- `git_is_not_run_to_draw_the_first_question` (rig): with the git shim on `PATH`, no marker exists while the question is up. Ctrl+C ends it.

### Verifying 1c-2

As 1b-4, and `cargo test --locked -p fusor-config --test trust`.

### Out of scope for 1c-2

A write guard for `trust.json`: the spec's open question 1. Instruction files in the record.

### How the reviewer checks 1c-2

- The comparison is one function, `new_rules`, called by the launch check, the change question, the guard and `--list`.
- `-p` never writes `trust.json`: `unattended` has no call of `remember`.
- No row is marked in the change question, and in the first question when there is a rule.
- `row_one_refusal` is the only place the owner and mode rule lives ("Needs the owner", item 1).
- With the shim on `PATH`, git runs only after an answer that trusts.

## Part 2a-1: keys before models, the shared key step, the two notes

**Base:** the merge of 1c-2.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` | `Plan`, `Cannot`, `plan`. 6 tests. |
| `crates/fusor-code/src/headless.rs` | `ModelError::NoSidekick`'s text (`92` to `96`). |
| `crates/fusor-code/src/launch.rs` | `-p` uses `plan`; the two notes (`670` to `672`). |
| `crates/fusor-code/src/setup.rs` | The key loop (`183` to `260`) becomes `key_step`. |
| `crates/fusor-git/src/runner.rs`, `user_repo.rs` | `GitError::NotAWorkTree` and `GitError::NoCommits` (D19). |
| `crates/fusor-provider/src/pairing.rs` | `pairings(available) -> Vec<Pairing>`: every pair the keys can run, `default_pairing`'s first. |
| `crates/fusor-tui/src/commands.rs` | `/status` adds the reason after `delegation: off`. |
| Tests | `crates/fusor-code/tests/{headless,delegation,setup}.rs`, `crates/fusor-provider/tests/pairing.rs`. |
| `docs/headless.md`, `CHANGELOG.md` | The new texts. |

### Task 17: `-p` checks keys first

**Pins first,** added and passing before any change, in `crates/fusor-code/tests/headless.rs`:

- `print_mode_keeps_its_text_for_an_openai_key_alone`: exit 2 and the whole of today's sentence (`pairing.rs:40` to `42`).
- `print_mode_keeps_its_exit_2_for_a_missing_key`: an Anthropic key, `--model openai:gpt-6-luna --no-delegate`: exit 2 and `` fusor: set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup` ``.
- `print_mode_keeps_its_exit_2_for_a_lead_with_no_price`: exit 2 and today's text.

Then build `plan` and use it in `-p`:

| `plan` gives | `-p` prints, exit 2 |
| --- | --- |
| `NoKey` | `fusor: no provider key found, and -p never asks. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, or run fusor setup.` |
| `LeadAlone` | `fusor: openai:gpt-6-luna leads, but the keys present give no default sidekick. Name one with --sidekick-model, or pass --no-delegate to run the lead alone.` |
| `Cannot` | `fusor: ` and its `today` |

**Failing tests first:**

- `no_key_is_reported_as_no_key_even_when_a_lead_is_named` (`headless.rs` tests): `~/.claude/settings.json` holds `"model": "fable"`, no key: exit 2 with the no-key text. Today it is the sidekick text.
- `print_mode_keeps_exit_2_for_a_named_lead_with_no_sidekick`: the whole new sentence. The existing `p_named_lead_without_a_sidekick_asks_for_sidekick_model` passes unchanged.
- In `first_run.rs`: `no_key_comes_before_every_model_check`, `a_lead_that_can_run_with_no_sidekick_is_lead_alone`, `a_saved_lead_without_its_key_cannot_run`, `a_saved_sidekick_without_its_key_cannot_run`, `an_openai_key_alone_with_nothing_named_gives_no_fusion`, `a_session_that_cannot_delegate_checks_no_sidekick`.
- `pairings_lists_every_pair_the_keys_can_run_and_the_default_first` (`crates/fusor-provider/tests/pairing.rs`).

### Task 18: the key step, shared

```rust
/// Finds or asks for each provider's key and tests it, as `fusor setup` always has.
/// `only` limits it to one provider. Typed keys that pass are stored.
pub(crate) fn key_step(io: &mut dyn KeyIo, env: &BTreeMap<String, String>, stored: &Keys, only: Option<ProviderId>, …) -> KeyOutcome;
```

`setup::run` calls it and prints what it printed before, byte for byte. The asking (`ask`, `setup.rs:67`) and the test of a key (`163` to `179`) go behind `KeyIo`, so a unit test passes scripted answers and makes no request.

**Failing tests first:**

- `the_key_step_asks_in_setups_order_and_stores_only_typed_keys` (`setup.rs` tests): scripted answers; the three prompts in order; an environment key is not stored.
- `the_key_step_for_one_provider_asks_once`.
- All eleven tests of `crates/fusor-code/tests/setup.rs` pass unchanged. They are the pin.

### Task 19: the two notes

`UserRepo::discover` returns the two new variants. Their text is today's, so `fusor.delegation` does not change (D20). Launch prints, in both modes, in place of the generic line:

```
fusor: not a git repository, so the lead works alone (no sidekick). git init and a first commit turn delegation on.
fusor: this repository has no commits yet, so the lead works alone (no sidekick). Make a first commit to turn delegation on.
```

Every other reason keeps `fusor: delegation off: <reason>`, with the reason shown safely (correction 10). `/status` says `delegation: off (not a git repository)`, `(no commits yet)`, `(--no-delegate)`, `(this folder's files are not loaded)`, or the reason.

**Failing tests first:**

- `outside_git_the_note_is_one_line` (`delegation.rs`): the first line, once, and no `rev-parse` in stderr. `p_in_non_git_dir_runs_without_delegation` (`533`) changes one assertion: the line it counts. Its JSON checks stay.
- `a_repository_with_no_commit_says_how_to_turn_delegation_on` (`delegation.rs`).
- `every_other_reason_keeps_its_line`: the autocrlf test (`551`) passes unchanged.
- `status_says_why_delegation_is_off` (`commands/tests.rs`).

### Verifying 2a-1

```
cargo test --locked -p fusor-code --test headless
cargo test --locked -p fusor-code --test delegation
cargo test --locked -p fusor-code --test setup
cargo test --locked -p fusor-code --bin fusor
cargo test --locked -p fusor-provider --test pairing
cargo test --locked -p fusor-git
cargo clippy --locked --workspace --all-targets -- -D warnings
```

### Out of scope for 2a-1

Any question. The harness-copy line. `NoPairing`'s texts.

### How the reviewer checks 2a-1

- Every `-p` stop keeps its exit code: read the table against the three pins and the existing tests.
- `fusor setup`'s output is unchanged: its tests were not edited.
- `git grep -n 'GitError::Refused' crates` shows no place that should now match a new variant.

## Part 2a-2: the key step, the lead alone and the launch question at launch

**Base:** the merge of 2a-1.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` | `launch_question`; the loop that turns a `Plan` into models. 10 tests. |
| `crates/fusor-code/src/launch.rs` | The chat's `prepare` takes the input and the process's answers, and uses the loop. Under the rig: `plan` skips its key checks only when `FUSOR_RIG_SKIP_KEYS` is set, and a typed key that starts `sk-ant-test` passes its test with no request. Both are read only in a build with the `test-rig` feature and debug assertions. |
| `crates/fusor-code/src/tui_cmd.rs` | `chat` passes them. |
| `crates/fusor-tui/src/lib.rs`, `models.rs` | `model_name` and `sent_to` are exported (`models.rs:88`, `119` become `pub`). |
| `crates/fusor-tui/tests/terminal.rs` | `Rig::launch` sets `FUSOR_RIG_SKIP_KEYS=1`, so every existing test, which has no key, starts as before. `Rig::bare` does not set it. 3 tests. |
| `docs/setup.md`, `CHANGELOG.md` | The first run with no key. |

### Task 20: no key, and the lead alone

In the chat, where `-p` exits:

- **`NoKey`:** print

```
Fusor needs a key from a model provider. None was found in the environment
or in ~/.fusor/credentials.json. An Anthropic key alone is enough to start.
Keys you type are saved to ~/.fusor/credentials.json, readable only by you.
```

  then `key_step`, with setup's prompts and hidden input. With a usable key the keys are read again and `plan` runs again. With none: `No key entered, so Fusor did not start. Run fusor again when you have one.` and exit 2.
- **`LeadAlone`:** the session starts with no sidekick and delegation off, and says `fusor: no sidekick can run with the keys present, so the lead works alone. fusor setup adds a key.`

The key step runs in cooked mode, after `ask` has left raw mode, on a blocking thread.

**Failing tests first,** in `first_run.rs`, with a scripted `KeyIo` and a scripted answer source in place of the terminal:

- `with_no_key_the_key_step_runs_and_the_launch_goes_on`.
- `declining_every_key_exits_2_with_one_line`.
- `a_named_lead_with_no_sidekick_starts_alone_and_says_so`: an OpenAI key and `--model openai:gpt-6-luna` in a repository with a commit: no sidekick, the line, delegation off with the reason `no sidekick can run with the keys present`.
- `a_bare_fusor_with_no_key_asks_for_one_then_opens_the_chat_on_a_real_terminal` (rig, `Rig::bare` with no key variable): the three lines; a key typed at the first prompt, Enter at the other two; the chat reaches `ready (`; `credentials.json` is mode 0600 and holds the key; the key is in no output.

### Task 21: the launch question

```
Your default lead is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found.

  1. Use Opus 5.5 ✦ Haiku 5.5 for this session
     sent to Anthropic · $4/$20 ✦ $0.10/$0.50 per million tokens, list rates
  2. Enter an OpenAI key
  3. Quit

No row is marked. Press ↑ ↓ or 1 to 3, then Enter.
```

- **The first line** by cause: `… but no OpenAI key was found.` · `… but it has no price row, so Fusor cannot price its turns.` · `… but its provider is not in this build.` · `With an OpenAI key alone, no default fusion can run.` · `Your default sidekick is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found.` A model from another file starts `The model in ~/.claude/settings.json is …`; one from `--model` starts `The model you named is …`.
- **The rows that run something** come from `pairings` and the price table: both models have a key and a price row. For an OpenAI key alone: `Use GPT-6 Luna alone for this session`, with its rates. For a sidekick that cannot run: the pair the keys allow, and `Use Opus 5.5 alone for this session`. A session that cannot delegate names the lead alone (D24). None is offered when nothing can run. A row changes nothing saved.
- **The key row** runs `key_step` for one provider (D22), then `plan` again. It is left out when the cause is not a key.
- **Quit,** Esc and Ctrl+C: exit 2.
- Names are `fusor_tui::model_name`; the place is `fusor_tui::sent_to`; rates are the price table's (D23). Nothing in it comes from the folder.

**Failing tests first,** in `first_run.rs`:

- `a_saved_lead_without_its_key_asks_and_never_switches_by_itself`: the whole text; a scripted Quit gives exit 2 and no models.
- `a_saved_sidekick_without_its_key_asks`: two rows that run something.
- `an_openai_key_alone_asks_before_luna_leads_alone`.
- `the_launch_question_shows_list_rates_and_marks_no_row`: the rates are the test's own price table's, and `marked` is `None`.
- `a_model_from_the_claude_settings_file_is_named_as_such`.
- `a_lead_with_no_price_row_offers_no_key_row`.
- `the_key_row_asks_for_one_key_and_plans_again`.

On the rig:

- `a_saved_lead_without_its_key_asks_on_a_real_terminal`: `lead.model` is `openai:gpt-6-luna`, an Anthropic key. The question; after the pause, `1`, then Enter; the chat opens on Opus 5.5.
- `enter_alone_at_the_launch_question_does_nothing`.

### Verifying 2a-2

As 1b-4, with `first_run` in place of the test filter, and `cargo test --locked -p fusor-code --test setup`.

### Out of scope for 2a-2

Saving anything. ChatGPT sign-in: when its step 5 lands, the key step and this question inherit `Continue with ChatGPT` from setup.

### How the reviewer checks 2a-2

- Nothing switches without a choice: every `Plan` but `Run` and `LeadAlone` ends in a question or an exit.
- The key step and the question read the environment and `~/.fusor` only.
- A typed key is never printed, and the rig's shortcut for testing a key is under the `test-rig` feature.
- `-p` is as after 2a-1: `headless.rs` tests were not edited.

## Part 2b: the shared writer and the defaults question

**Base:** the merge of 2a-2.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/defaults.rs` (new) | `write_pairing`, `settle`, `defaults_question`, `destination_question`, `ask_defaults`. 14 tests. |
| `crates/fusor-code/src/setup.rs` | `write_pairing` (`341` to `372`) and its two tests (`381`, `409`) move out; setup calls the new one. |
| `crates/fusor-code/src/first_run.rs`, `launch.rs` | The question after the models are known; a pick replaces the session's models. |
| `crates/fusor-code/src/main.rs` | `mod defaults;`. |
| `crates/fusor-tui/tests/terminal.rs` | 2 tests. |
| `docs/setup.md`, `README.md`, `CHANGELOG.md` | The first run. |

### Task 22: the one writer

`write_pairing(fusor_dir, lead, sidekick) -> Result<(), NotSaved>` is the only code that writes `~/.fusor/settings.json`.

- **What it writes:** `lead.model` and `sidekick.model`, each a full `provider:model` reference.
- **The merge:** every other key in the file is kept. A `lead` or `sidekick` that is not an object is replaced by one, as today (`setup.rs:359` to `365`).
- **The directory:** made with mode 0700 when missing.
- **The mode:** a new file gets 0600. An existing file keeps its mode.
- **The write:** `credentials::write_whole` (`credentials.rs:144`): a temporary file beside the target, synced, renamed over it.
- **A link:** `settle(file)` resolves a linked file and the write replaces the file the link names, as today (`setup.rs:345`). It is one function so that a ruling can change it ("Needs the owner", item 2).
- **Never:** a file in the folder, or `~/.claude/settings.json`.
- **When it cannot write:** the file is left as it was. A file that is not a JSON object gives `NotSaved::NotAnObject`; any other failure gives `NotSaved::Io`. The choice still applies to this session.

**Failing tests first,** in `defaults.rs`:

- `a_new_settings_file_is_0600_and_an_existing_one_keeps_its_mode`.
- `the_writer_keeps_other_keys_and_writes_through_a_link`: the moved link test, plus a second key kept.
- `the_writer_leaves_a_file_that_is_not_an_object`: `[]` and `{not json`: the bytes are unchanged and the error is `NotAnObject`.
- `the_writer_makes_the_directory_0700`.
- `the_writer_replaces_the_file_whole_and_leaves_no_temporary_file`: the moved test.
- `setup_writes_pairing_and_credentials_0600` (`crates/fusor-code/tests/setup.rs:128`) passes unchanged: the mode it checks is the credentials file's. No test pins 0644 for the settings file.

### Task 23: the defaults question

```
Pick the models new sessions start with. The lead plans and reviews; the
sidekick does the delegated work. Rates are list prices per million tokens,
input/output.

❯ 1. Opus 5.5 ✦ GPT-6 Luna    $4/$20 ✦ $0.10/$0.50    Anthropic, OpenAI    recommended · in use
  2. Opus 5.5 ✦ Haiku 5.5     $4/$20 ✦ $0.10/$0.50    Anthropic
  3. Not now

Enter saves the marked row to ~/.fusor/settings.json. ↑ ↓ or 1 to 3 move.
```

- **Asked when** `lead.model` or `sidekick.model` is not set in `~/.fusor/settings.json`, the keys can run at least one pair, and D25 holds. A `model` in `~/.claude/settings.json` sets neither. A settings file that could not be read counts as not set.
- **The rows** are `pairings(available)` with a key and a price row for both models. `default_pairing`'s is first, noted `recommended`. The pair this launch would run is noted `in use`. When it is not a listed pair it gets a row of its own. In a session with no sidekick, the pair in use is the lead and the sidekick `choose_models` would give if the session could delegate.
- **A lead from a folder's `model`** (`Models.folder_model`, 1a) is not `in use` and gets no row. The pair the person's own settings and keys give takes its place, and Fusor says `This folder's model (.claude/settings.json) runs this session and is not offered as a default.`
- **The mark** starts on the pair in use.
- **A row that sends code where the pair in use does not** asks once more (D26):

```
Opus 5.5 ✦ GPT-6 Luna sends code to OpenAI as well as Anthropic.

  1. Save it and use it
  2. Back

No row is marked. Press ↑ ↓ or 1 to 2, then Enter.
```

  Back and Esc return to the list.
- **A pick** is saved, and this session's models become the pick: `Saved to ~/.fusor/settings.json: lead anthropic:claude-opus-5-5, sidekick openai:gpt-6-luna. /model changes the lead.` In a session with a folder's `model`, the session keeps its lead and the pick is saved only.
- **Not now** and Esc: `No default saved. Fusor will ask again next time.`
- **Ctrl+C:** the terminal is restored, nothing is saved, exit 130.
- **Not saved:** `Not saved: ~/.fusor/settings.json is not a JSON object. Fix it, and Fusor will ask again next time.` (or D27). The session uses the pick.
- **A session that cannot delegate** is still asked, and says its lead-alone line after.
- **Never asked** in `-p`, with no terminal, or when the keys can run no pair.

**Failing tests first,** in `defaults.rs`, with a scripted answer source:

- `the_recommended_pair_is_first_and_the_mark_is_on_the_pair_in_use`: Anthropic and OpenAI keys, `model: fable` in the person's other file: three pair rows, the third `Fable 5.2 ✦ Haiku 5.5` marked and `in use`.
- `every_row_shows_list_rates_and_where_code_goes`: the whole text against the test's own price table.
- `a_pair_at_a_new_destination_asks_again_before_it_is_saved`: Enter on the first row brings the second question; Back saves nothing; `Save it and use it` saves.
- `a_pick_within_the_same_destinations_asks_nothing_more`.
- `not_now_saves_nothing_and_the_next_launch_asks_again`: no file is made; the "asked when" function still says yes.
- `a_saved_lead_alone_does_not_end_the_offer_of_a_sidekick`.
- `a_model_in_the_claude_settings_file_is_not_a_default`.
- `a_session_that_cannot_delegate_is_still_asked`.
- `no_row_comes_from_a_folders_settings`: a trusted folder whose files name models and hold an allow rule: the rows are those of the same call with no folder file.
- `a_lead_from_a_folders_model_is_not_in_use_and_is_never_saved`: the line is said; the saved file holds the person's pair.
- `a_named_model_or_a_resume_is_not_asked` (D25).
- `a_file_that_cannot_be_written_keeps_the_pick_for_this_session_and_says_so`.
- `print_mode_asks_nothing` (`crates/fusor-code/tests/headless.rs`): `-p` with no default set runs the pairing and makes no settings file.

On the rig:

- `a_launch_with_no_default_asks_and_enter_saves_both_models_on_a_real_terminal`: a remembered folder, one Anthropic key. One Enter after the pause. The saved line; `settings.json` holds both models and keeps `launchBanner`; its mode is unchanged; the chat opens. A second launch asks nothing.
- `two_enters_start_a_fresh_repository_and_neither_is_asked_again`: the release unit's promise. A fresh repository, one key, nothing saved: Enter at the trust question, Enter at the defaults question, the chat. A second launch reaches `ready (` with no question.

### Verifying 2b

```
cargo test --locked -p fusor-code --bin fusor defaults
cargo test --locked -p fusor-code --test setup
cargo test --locked -p fusor-code --test headless
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
```

Integrator only: `cargo test --locked --workspace`; `cargo deny check`; `node --test npm/*.test.js`; the release.

### Out of scope for 2b

The first-run screen (the spec's step 5). `/model save`, `fusions` and `--fusion`. Setup's wording.

### How the reviewer checks 2b

- `git grep -n 'settings.json' crates/fusor-code/src` shows one writer.
- The writer's target is under the Fusor home only.
- The rows are built from the keys, the price table and `pairings`. `defaults_question` takes no settings value that a folder's file can set.
- A new destination's question cannot be skipped: there is no path from Enter on such a row to `write_pairing` but through it.
- `fusor setup` prints what it printed: its tests were not edited.

## Safety checks the reviewer can run on the whole unit

1. **Nothing from the folder is printed in a question but its path and its rules, made safe.** In a folder whose name, branch, `CLAUDE.md`, `model` and `env` value each hold a marker word and an escape sequence, run `fusor` in a pty and search the raw output: the markers of the branch, the file, the model and the value are absent, and no escape from the folder is present.
2. **No git command and no settings load before the answer.** Put a `git` that writes a marker first on `PATH`. The marker is absent while the first question is up, and absent after "No".
3. **A folder cannot pre-seed the trust file.** A folder that holds its own `trust.json`, `.fusor/trust.json` and a `settings.json` with every trust-like key is still asked. `grep -rn 'trust.json' crates/*/src` shows the file opened only under the Fusor home.
4. **A hostile folder's settings cannot pick a model or a provider.** With the fixture trusted and each value of the spec's table as its `model`, `lead.model` and `sidekick.model`, the request goes where the person's own settings send it.
5. **No answer without a person.** Pipe `1\n`, a paste and a burst at the question: none answers. `-p` and a launch with no terminal never show it.
6. **Trust does not grow.** A clone made below a remembered folder, a directory put at its path, and a rule added by a checkout each ask, or are exit 3 in `-p`.
7. **`crates/fusor-policy` is untouched:** `git diff --stat 4a5acc0 -- crates/fusor-policy` is empty.

## File overlaps and merge order

**Steps 1 and 2 merge first.** The parked work rebases over them.

| File | These parts | Parked work | What the later one must keep |
| --- | --- | --- | --- |
| `crates/fusor-code/src/launch.rs` | Every part but 1b-1 | Sign-in 4d (`Launch.openai_key`, `key_provider`); picker 3a, 3b, 3f, 3k | The trust decision at the top of `prepare_resuming`; `plan` before the models |
| `crates/fusor-code/src/headless.rs` | 1a, 1b-2, 1b-3, 1c-1, 2a-1 | Sign-in 4d (`drive`), step 5; picker 3f (`drive`) | `LoadOptions`' two fields; `choose_models`' folder rule |
| `crates/fusor-code/src/tui_cmd.rs` | 1b-2, 1b-4, 2a-2 | Sign-in 4d (`summary`), 4f (`plan_hooks` in the `TuiLaunch` literal); picker 3f | Both add a field to the same literal (`238` to `270`): keep both |
| `crates/fusor-code/src/setup.rs` | 2a-1 (`key_step`), 2b (the writer leaves) | Sign-in step 5 (`Continue with ChatGPT`) | Step 5 adds its offer inside `key_step`, so launch inherits it |
| `crates/fusor-provider/src/pairing.rs` | 2a-1 (`pairings`) | Sign-in step 5; picker 3a (`Fusion`, `FUSIONS`) | After 3a, `pairings` reads the table of fusions, and 2b's question gains its rows |
| `crates/fusor-provider/tests/pairing.rs` | 2a-1, one test | Picker 3a, three tests | Both add tests |
| `crates/fusor-tui/src/lib.rs` | 1b-1, 1b-2, 1b-3, 2a-2 | Sign-in 4f (`plan_prompt`, `TuiLaunch.plan_hooks`) | Both fields of `TuiLaunch`; both arms of the loop |
| `crates/fusor-tui/src/commands.rs` | 1b-2, 2a-1 (`status`) | Sign-in 4f; picker 3f to 3j (`status`, `Controls`) | The trust line and the delegation reason in `status` |
| `crates/fusor-tui/src/models.rs` | 2a-2, two functions made public | Picker 3f to 3k | The two exports |
| `crates/fusor-tui/src/{tests.rs,panel/tests.rs}` | 1b-2, the `TuiLaunch` literals | Sign-in 4f, the same literals | Both fields |
| `crates/fusor-tui/tests/terminal.rs` | 1b-4, 1c-2, 2a-2, 2b | Picker 3k, one test | `Rig::bare` beside `Rig::launch` |
| `crates/fusor-protocol/src/journal.rs` | 1b-2, one entry | Sign-in 4c is merged; 4f adds entries | `has_supervisor_records` and `journal_entry` must name every new entry |
| `CHANGELOG.md` | Most parts | All | Entries under `[Unreleased]` |

- **Sign-in step 4, parts 4d to 4g,** edit `launch.rs`, `headless.rs` and `tui_cmd.rs` in other functions than these parts do, but in the same files. They rebase over 2b.
- **Sign-in step 5** changes what "no key" means: a sign-in counts as OpenAI access. It rebases over 2b and changes `plan`'s first check and `key_step`.
- **The picker's step 3** rebases over 2b. Its part 3a then feeds `pairings`. The spec's step 5 (the first-run screen) waits for its part 3j and is not in this plan.
- **Live-pairing step 4** loses the two model refusals to 1a and the writer to 2b.

## Out of scope for every part

- The spec's steps 3 to 6: the three two-row questions, the no-terminal text, `-p` landing as hold, `FUSOR.md`, the first-run screen, a folder's `AGENTS.md`.
- Memory.
- Any change to `crates/fusor-policy`, and any new protection for `~/.fusor`.
- The escaping of instruction paths in the system prompt (the spec's step 4).
- A version bump, a tag or a release.

## Noted, not fixed

- **A key pressed while the reader is starved** can be handed over after the pause (D4).
- **An older build** resumes a session that was started without the folder's files as if it had them, when the folder is trusted there: it cannot read the new journal entry and falls back as it does for any journal it cannot read (`launch.rs:701`).
- **A local settings file that a pull adds during a session** is outside the guard when git said "untracked" at launch, because the spec keeps git's first answer.
- **The key step leaves the terminal as `fusor setup` does** if the program is killed while a hidden prompt is up. Nothing here changes how a hidden prompt is read.
- **The lines a question leaves appear twice:** in the scrollback, and as the chat's first notes (D7).
- **A command that a folder's allow rule approves can write `trust.json`.** The spec says so and designs no guard (its open question 1).
