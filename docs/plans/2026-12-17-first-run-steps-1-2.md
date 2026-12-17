# First run, build steps 1 and 2: the trust question, and a launch that starts

**Spec:** `docs/specs/2026-12-17-first-run.md`, on `main` since pull request 196 merged. This plan was first written against the spec's commit `b8f6325`. The pull request that carries this plan also edits the spec; every edit is listed under "Spec edits this plan makes". Read all of the spec before building: sections 1, 2 and 6 in full, the two rows of section 3 that part 2a builds, and "Build order". Where the spec's text and this plan's differ on words shown to a person, the spec wins. Where the spec has moved on from the commit this plan lands in, stop and tell the lead.

**Status:** revised after an independent review, which found six major and four minor problems and some smaller notes. All are applied, with seven rulings by the lead (R1 to R7, below). It was revised again after the review bot's three findings on the pull request, which are one family: a check and a use that each read the same thing. All three were real. The rule and the sweep are in "One read for a check and its use". Nothing in that round changes what part 1a or part 1b-1 builds. The revised text has not had a review of its own.

**Base commit:** `4a5acc0` on `main`, the merge of pull request 196. Every file and line reference below was checked against that tree. A part starts on `main` as it stands when the parts it depends on have merged.

**What these two steps are.** Today a bare `fusor` cannot be started without a fight. It exits at the trust gate. `--trust PATH` is a usage error. With a `model` in `~/.claude/settings.json` and no key, it reports a missing sidekick when the real fault is the missing key. Steps 1 and 2 make a bare `fusor` ask whether to trust the folder, ask for a key when there is none, never stop on models when a key exists, and offer to save default models. They are one release unit: no release is cut with only some of their parts.

## The order: two lanes, ten pull requests

The spec names five parts. Four of them are over 1,200 changed lines, so each is cut along a seam. The design is the spec's. The order is cut again here (ruling R7) for two ends: the first thing a person sees comes as early as possible, and two builders can work at once without editing the same lines.

- **Lane A, keys and models:** 2a-1, then 2a-2, then 2b. It does not depend on trust.
- **Lane B, trust:** 1a, then 1b-1, then the question in its simplest safe form (1b-2), then the session without the folder's files (1b-3), then the rules and the rebuild guard (1b-4), then remembering (1c-1, 1c-2).

The names 1b-2, 1b-3 and 1b-4 do not mean what they meant in this plan's first draft. Use the table.

| Pull request | Lane | Depends on | Files (under `crates/` unless a path says otherwise) | Estimate | What a person sees after it |
| --- | --- | --- | --- | --- | --- |
| **1a** A folder never chooses where code is sent, and never loosens the permission mode | B | nothing | `fusor-config/src/settings.rs`; `fusor-code/src/{headless,launch,config_cmd}.rs`; tests in `fusor-config/tests/settings.rs`, `fusor-code/tests/trust_gate.rs`; `CHANGELOG.md` | about 720 | A trusted folder's `lead.model` and `sidekick.model` are refused, each with a line that names it. Its `model` is used only where the person's own lead already goes. Its permission mode cannot loosen one the person set. A bare `fusor` still exits 3 |
| **1b-1** The list reader and the pre-chat seam | B | nothing; it shares no line with 1a | new `fusor-tui/src/ask.rs`, `fusor-tui/src/ask/tests.rs`, `fusor-code/src/prechat.rs`, `fusor-tui/tests/terminal/{trust,models}.rs`; `fusor-tui/src/lib.rs`; `fusor-code/src/{main,launch,tui_cmd,headless}.rs` (the seam only); `fusor-code/Cargo.toml`; `fusor-tui/tests/terminal.rs` | about 1,190 | Nothing new. An interrupt before the chat opens still ends the program with exit 130, now through Fusor's own handler |
| **2a-1** Keys before models in `-p`; the shared key step; the two one-line notes | A | 1a, for one block of `launch.rs` (Task 21 is built last) | new `fusor-code/src/launch_plan.rs`; `fusor-code/src/{main,headless,launch,setup,tui_cmd}.rs`; `fusor-git/src/{runner,user_repo}.rs`; `fusor-provider/src/pairing.rs`; `fusor-tui/src/{lib,commands}.rs`; tests; `docs/headless.md`; `CHANGELOG.md` | about 870 | `-p` with no key says so even when a lead is named. Outside a repository, and in one with no commit, the note is one line, and `/status` gives the reason. `fusor setup` behaves as before |
| **1b-2** The trust question, in its simplest safe form | B | 1a, 1b-1 | new `fusor-config/src/accepted.rs`, `fusor-config/tests/accepted.rs`, `fusor-code/src/first_run.rs`; `fusor-config/src/{settings,fs,lib}.rs`; `fusor-config/Cargo.toml`; `fusor-code/src/{main,prechat,launch,tui_cmd,trust_cmd}.rs`; `fusor-tui/src/{lib,commands}.rs`; tests; `README.md`; `SECURITY.md`; `CHANGELOG.md` | about 1,210 | **A bare `fusor` asks.** In a folder whose settings carry no allow rule and no mode it offers `Yes, for this session only` and `Quit`, and Enter opens the chat. It asks at every launch; `fusor trust` once still ends the asking, as today. A folder whose settings do carry an allow rule or a mode keeps today's refusal, with one more line that names `--trust`. `-p` and a launch with no terminal are as before |
| **2a-2** The key step, the lead alone and the launch question at an interactive launch | A | 2a-1, 1b-1 | `fusor-code/src/{launch_plan,prechat,launch,setup}.rs`; `fusor-tui/src/{lib,models}.rs`; `fusor-tui/tests/terminal.rs` (one line), `fusor-tui/tests/terminal/models.rs`; `docs/setup.md`; `CHANGELOG.md` | about 1,250 | An interactive launch with no key asks for one. A named lead with no possible sidekick starts alone. A model that cannot run gets a question. Until 1b-2 has merged, these are seen only in a trusted folder or with `--trust` |
| **1b-3** The session without the folder's files | B | 1b-2; and 2a-1 merged first (two shared places in `launch.rs`) | `fusor-code/src/{first_run,headless,launch,tui_cmd}.rs`; `fusor-protocol/src/journal.rs`; `fusor-supervisor/src/{reconcile,redact,supervisor}.rs`; `fusor-config/src/instructions.rs`; `fusor-agent/src/prompt.rs`; `fusor-tui/src/resume.rs`; tests; `docs/headless.md`; `SECURITY.md` | about 1,110 | The question gains `No, start without this folder's files`. `fusor --no-trust` and `fusor -p --no-trust` start a lead alone on the person's own settings. In the home directory a bare `fusor` starts that way and says why. The refusal for a folder with rules names `--no-trust` too |
| **2b** The shared writer and the defaults question | A | 2a-2 | new `fusor-code/src/defaults.rs`; `fusor-code/src/{main,setup,launch_plan,launch}.rs`; `fusor-tui/tests/terminal/models.rs`; `docs/setup.md`; `README.md`; `CHANGELOG.md` | about 1,150 | A launch with a default not set asks which pair to save |
| **1b-4** The folder's rules shown, and the refused rebuild | B | 1b-3 | `fusor-config/src/{accepted,fs,lib}.rs`; `fusor-code/src/{first_run,headless,launch}.rs`; `fusor-tui/src/lib.rs`; tests; `README.md`; `SECURITY.md`; `CHANGELOG.md` | about 950 | A folder whose settings carry rules gets the question too: the rules are shown and no row is marked. A rule that a pull or a checkout adds during a session is not applied, and the person is told |
| **1c-1** The trust file's `folders` key, `fusor trust --list` and `--forget`, `--trust PATH` | B | 1b-4 | `fusor-config/src/trust.rs`; `fusor-code/src/{main,trust_cmd,headless,first_run}.rs`; tests; `README.md`; `docs/headless.md` | about 1,010 | `fusor trust --list` and `--forget` exist. `--trust PATH` is accepted. Nothing writes a `folders` record yet, so launches are as after 1b-4 |
| **1c-2** The remembered row, the launch check, the change question, the `-p` texts | B | 1c-1 | `fusor-code/src/{first_run,config_cmd}.rs`; tests; `README.md`; `SECURITY.md`; `CHANGELOG.md` | about 1,230 | The question's first row remembers one folder, and in an ordinary folder the mark starts on it. A remembered folder is not asked about again until its settings gain a rule. `-p` in an untrusted folder says the new text |

These figures already hold 40 per cent over a first count, which is what earlier parts ran over. The sum is about 10,690 changed lines. Four figures grew with the bot's findings: 1b-2 by 60, 1b-4 by 130, 1c-1 by 130 and 1c-2 by 50. **The stop:** a builder whose pull request passes 1,300 changed lines stops and reports. The builder does not trim tests to fit. 2a-2, 1c-2, 1b-2 and 1b-1 are the nearest. 2a-2's seam is between Task 24 and Task 25: after Task 24 alone, a model that cannot run still exits 2 with today's text. 1c-2's seam is `fusor config report` (the second half of Task 19: `config_cmd.rs` and its three tests), which can follow alone. 1b-2's seam is between Task 6 and Task 7: Task 6 alone changes nothing a person sees but the bounded read. 1b-1's seam is between Task 4 and Task 5.

**Every pull request leaves a program that is safe and says the truth,** in any order the table allows. The last column says what a person sees. Three points need saying:

- **After 1b-2 and before 1b-4,** session trust is what `--trust` is today. A rule that a pull adds during the session is applied, and an on-demand instruction file loads from a nested repository. So the question's text in 1b-2 does not say "If that changes, Fusor asks before using them", and does not ask in a folder that already has an allow rule or a mode. 1b-4 adds that sentence when it is true.
- **After 1b-2 and before 1b-3,** the home directory, `/` and a directory above home get one line and exit 3 (Task 8), because the session that 1b-3 gives them does not exist yet.
- **The release** is cut only when all ten have merged. The check for that is one test, `two_enters_start_a_fresh_repository_and_neither_is_asked_again`, added by whichever of 2b and 1c-2 merges last.

### Where the lanes meet

Two builders can work at once because each shared file is cut by function, and two new files keep the lanes' new code apart: lane B's `first_run.rs` and lane A's `launch_plan.rs`. 1b-1 makes the one seam both lanes need (the pre-chat state and the changed signatures), so neither lane changes a signature after it.

| File | Lane A's places | Lane B's places | Collision, and the order that settles it |
| --- | --- | --- | --- |
| `fusor-code/src/launch.rs`, all in `prepare_resuming` (`224`) unless named | The keys (`331`). The models (`352` to `363`). The load of the prices (`446` to `449`), which moves up to feed `plan`. The delegation-off line (`670` to `672`) | 1b-1: the four signatures (`187` to `229`) and one line after `cancel_on_signals` (`523`). 1a: one block after the lead's notes (`365` to `372`) and the mode (`402` to `413`). 1b-2: the trust block (`268` to `281`), the instruction view (`320`), the on-demand loader (`719` to `720`). 1b-3: the `--land` check (`238` to `253`), `discover` (`350`), the delegation match (`607` to `643`), the generic line (`670` to `672`), `resumable` (`921`). 1b-4: the settings load (`281`), the `LoadOptions` literal and the first build (`427` to `441`) | **Two, both between 2a-1 and 1b-3:** `discover` at `350` sits beside the models at `352`, and both change `670` to `672`. **2a-1 merges before 1b-3.** If lane A is late, 1b-3 merges and 2a-1 rebases over those two places and keeps both changes. **1a merges before 2a-1's Task 21:** the two hunks are apart (`352` to `363`, and after `372`), but 1a's block reads the `models` value that Task 21 rebinds |
| `fusor-code/src/headless.rs` | `impl Display for ModelError` (`87` to `99`) | `Models` (`67` to `75`) and `choose_models` (`122` to `213`) in 1a; `run` (`475` to `499`) in 1b-1; `RunArgs` (`344` to `406`) in 1b-3 and 1c-1; `LoadOptions` and `policy_loader` (`540` to `582`) in 1b-4; the test module | None: no function is shared |
| `fusor-code/src/tui_cmd.rs` | One field in the `TuiLaunch` literal, after `cache_note` (2a-1) | `run` and the two `prepare` calls in `chat` (`213` to `216`) in 1b-1; `run` again and one field at the end of the literal in 1b-2; `find` in 1b-3 | None |
| `fusor-code/src/prechat.rs` | One field, last in `Prechat` (2a-2) | The file (1b-1); one field, first after `signals` (1b-2) | None |
| `fusor-code/src/main.rs` | `mod launch_plan;` (2a-1), `mod defaults;` (2b) | `mod prechat;` (1b-1), `mod first_run;` (1b-2), the `Trust` command (1c-1) | `mod defaults;` and `mod first_run;` are neighbours in the list. The later one keeps both lines |
| `fusor-tui/src/lib.rs` | `TuiLaunch.delegation_off`, after `cache_note` (2a-1); two exports (2a-2) | `pub mod ask;` (1b-1); `FirstRun`, `TuiLaunch.first_run` as the last field, the notes at `Chat::start` (1b-2); one arm of the loop (1b-4) | None |
| `fusor-tui/src/commands.rs`, `status` (`460`) | The `delegation:` line (`485` to `488`) | One line after `mode:` (`480`) | None: three unchanged lines lie between. In `commands/tests.rs` lane A's test goes directly after `status_shows_the_profile_and_level` and lane B's at the end of the file |
| `fusor-tui/src/{tests.rs,panel/tests.rs}`, the `TuiLaunch` literals | One field after `cache_note` | One field at the end | None |
| `fusor-tui/tests/terminal.rs` and `tests/terminal/` | One line in `Rig::launch` (2a-2); every test in `terminal/models.rs` | `Rig::bare` and two `mod` lines (1b-1); every test in `terminal/trust.rs` | None |
| `crates/fusor-git` | `src/runner.rs`, `src/user_repo.rs` (2a-1) | Nothing: 1b-4 runs no git command (the spec's line 38) | None |
| `fusor-code/tests/` | `headless.rs`, `delegation.rs`, `setup.rs` | `trust_gate.rs`, `smoke.rs` | None |
| `fusor-code/src/setup.rs`, `fusor-provider/src/pairing.rs`, `docs/setup.md` | Lane A only | | None |
| `fusor-config`, `fusor-protocol`, `fusor-supervisor`, `fusor-agent`, `fusor-code/src/{trust_cmd,config_cmd}.rs`, `SECURITY.md` | | Lane B only | None |
| `CHANGELOG.md`, `README.md`, `docs/headless.md` | Entries and paragraphs of its own | Entries and paragraphs of its own | Both add lines under `[Unreleased]`. The later one keeps both |

**What 2a-2 does if 1b-1 has not merged: it waits.** It does not ship a plain numbered prompt read as a line. Reasons: such a prompt would be a second way to answer, with none of the reader's rules (a typed-ahead Enter would answer it), and it would be thrown away a week later. The wait is made short instead. 1b-1 shares no line with 1a, so lane B's builder opens it while 1a is in review, and it is reviewed first. If lane A still gets there first, its builder takes 2b's Task 26 (the shared writer, which needs no reader) and Task 24's unit tests, and comes back to the rest.

## The lead's rulings

Each ruling that changes the merged spec is a proposal to the owner. It is in the spec's numbered list and under "Needs the owner" below.

- **R1. `fusor trust DIR` keeps today's meaning exactly.** It writes a `dirs` entry that covers the tree, and nothing else. A folder covered by a `dirs` entry is trusted as today, in `-p` and in the chat: nothing is compared and nothing is checked for new rules. Only the question's remembered row writes a `folders` record, and only a folder trusted through a `folders` record gets the rules check. So a script that ran `fusor trust` once keeps working. A refused folder `lead.model` or `sidekick.model` gets its own named line, as `model` does.
- **R2. No device or inode is recorded or compared.** They change on network, container and copy-on-write filesystems, so comparing them would say "replaced" when nothing was. The residual risk: another repository placed at a remembered path is asked about only if its settings have a rule the person did not accept; with no new rule its instruction files load with no question, which a pull into the same repository could also change.
- **R3. The remembered row is refused only for a folder another user owns or that anyone can write** (mode bit `0o002`). A folder its group can write is allowed.
- **R4. The settings writer follows the spec.** A linked `~/.fusor/settings.json` is written through the link, as today.
- **R5. A folder's `permissions.defaultMode` never loosens the person's own mode.** Today it can (below, "What is there today"). 1a fixes it (Task 2).
- **R6. A folder's `env` entries are not rules.** No production code applies a folder's `env` (below), so the question must not say they let Fusor act. The question lists allow rules and the mode only. `env` is not shown, not compared and not stored.
- **R7. The order above.**

## Standing rules every part keeps

- `crates/fusor-policy` is frozen. No part edits it. If a task seems to need an edit there, stop and tell the lead.
- A folder's own settings never choose who pays or where code is sent, never grant themselves trust, and never answer or pre-seed a question.
- `-p`, `fusor setup` and `fusor trust` behave as today unless this plan names the change.
- Never read stored login credentials.
- Tests make no request to a real provider. They use a throwaway home and keys that are plainly fake (`sk-ant-test-key`).
- Write the failing test first, then the code.
- **The builder** has this plan, the spec and the repository, works with no network, and cannot commit. In every part these are for the integrator: the commit, the push and the pull request; `cargo test --locked --workspace`; `cargo deny check`; and the terminal rig when the builder's sandbox cannot open a pty. Each part's "Verifying" list is what the builder runs.
- **Code that has no caller yet** (1b-1's reader and seam, a field that a later part reads) takes a `dead_code` allowance with a comment that names the part that removes it, as `crates/fusor-code/src/main.rs:5` does today.

## Spec edits this plan makes

The spec is merged on `main`. The pull request that carries this plan edits it so that the two agree. Each edit follows a ruling or a review finding.

1. **`env` is not a rule (R6).** The words "and `env` entries" leave the definition of the folder's rules. The `env` rows leave both screens. The first form says `Its settings approve no command and set no permission mode today.` A rule is an allow entry or a mode; the `["env", NAME, DIGEST]` form, its digest and its tests are gone. A sentence says that whatever first applies a folder's `env` must add it to the question.
2. **No device or inode (R2).** The record is `{"rules": […]}`. The table row for a directory placed at a remembered path states the residual risk. `replaced` leaves `fusor trust --list`. The safety section no longer claims a replaced directory is caught.
3. **`fusor trust DIR` is exactly as today (R1).** It writes no `folders` record and has no cap. A folder trusted through a `dirs` entry, its own or one above, is never checked for rules. The "none is recorded" case and `rules not remembered` are gone. The `-p` text for a remembered folder with a new rule changes (edit 4).
4. **The `-p` text for a new rule** reads `fusor: the settings in /Users/you/src/app gained rules since you trusted it, and -p never asks. Run fusor there to review them, or pass --trust for this run.` It no longer names `fusor trust`, which under R1 would trust the tree with no check.
5. **The remembered row and who can write (R3):** refused for another user's folder, or one anyone can write (`0o002`). The reason reads `not offered: anyone can write to this folder`.
6. **A folder's permission mode never loosens the person's own (R5):** a new paragraph in section 1, and a line in 1a.
7. **A refused `lead.model` or `sidekick.model` is named** in a line of its own (R1).
8. **The key step asks again for a typed key that was refused,** has three last lines, not one, and gives the terminal back on Ctrl+C (findings 2 and 3).
9. **`not a git repository` is said only where the project root holds no `.git`** (finding 10).
10. **A folder's settings file must be a regular file of at most 1 MiB** to be read, before and after trust (finding 8).
11. **The working directory in the first message is escaped in step 1,** not step 4, because the session without the folder's files needs it (a smaller note of the review).
12. **`fusor config report` says how a folder is trusted** (finding 4).
13. **The rules accepted are the rules the question showed** (finding 7). The folder is not read again between the answer and the first policy build, and a first build that meets a new rule says `fusor: this folder's settings gained a rule you have not accepted. Run fusor again to review it.` and exits 2. Edit 18 replaces the first of these two sentences.
14. **A write to `trust.json` by the remembered row or by `--forget` applies one change to the file as it is on disk** (finding 6), and a record with no well-formed `rules` list makes the file invalid.
15. **The build order** says that the plan cuts steps 1 and 2 into ten pull requests in two lanes, and names the files and tests that changed with edits 1 to 14. The status line and the count of rules in section 6 follow.
16. **Eight new lines, 16 to 23, in "Proposed with this spec, awaiting the owner".** Lines 1 to 15 are left as they were; each new line says which it amends.
17. **The size and kind of a folder's settings file are checked on the open file** (the bot's third finding). The file is opened without blocking, so a file swapped for a pipe after any check cannot hang the launch.
18. **A check and the load it guards use one read of each file** (the bot's first finding). The sentence "the folder is not read again between the answer and the first policy build" is replaced: the folder is read again, by the launch's settings load and by each policy build, and each of those reads is checked against the accepted rules from the bytes it then applies. A launch check that finds rules removed takes them out of the record and adds none. The change question's row 1 records the rules the question drew.
19. **Every write to `trust.json` applies one change to the file as it is on disk, under a lock file, `~/.fusor/trust.lock`** (the bot's second finding). That now includes `fusor trust DIR`. A write that fails remembers nothing, says `Not remembered: <the error>.` and trusts the folder for this session.

## Corrections to the spec that need no edit to it

The plan departs from the spec's letter here, for the reason given. None changes what the spec means.

1. **The fixture has no allow rule.** The spec's test `a_folder_allow_rule_does_not_apply_after_no` names the `malicious-repo` fixture. That fixture's settings hold `env`, `apiKeyHelper`, `hooks`, `statusLine` and a refused mode, and no `permissions.allow` (`crates/fusor-code/tests/fixtures/malicious-repo/_claude/settings.json`). The tests write an allow rule into their own copy. The fixture's bytes do not change, so its existing guarantees stay as they are.
2. **No part asks git about the local settings file.** The spec's first draft had a "tracked-file rule": `.claude/settings.local.json` counted only when git tracked it. The review of 1b-4 bypassed it, and the spec's line 38 removed it: all three settings files count, always, in the question, the accepted rules, the guard, and 1c's record, launch check and change question.
3. **The file lists are short.** These steps also change: `crates/fusor-git/src/{runner,user_repo}.rs`; `crates/fusor-protocol/src/journal.rs`; `crates/fusor-supervisor/src/{reconcile,redact,supervisor}.rs`; `crates/fusor-agent/src/prompt.rs`; `crates/fusor-tui/src/{lib,resume,models}.rs`; `crates/fusor-tui/tests/terminal.rs` and two files under `tests/terminal/`; `crates/fusor-code/src/config_cmd.rs`; `crates/fusor-config/src/fs.rs` and a new `accepted.rs`; new `crates/fusor-code/src/{prechat,launch_plan}.rs`; `crates/fusor-code/Cargo.toml` (one feature, Task 5); tests in six crates.
4. **The terminal rig cannot start a bare `fusor`.** `Rig::launch` always passes `--trust`, `--no-delegate` and `--model anthropic:claude-opus-5-5` (`crates/fusor-tui/tests/terminal.rs:2036` to `2041`) and then waits for `ready (` (`2089` to `2093`). A question asked before the chat needs a second way in, `Rig::bare` (1b-1, Task 5).
5. **The question grows a row at a time.** The spec says row 1 is "not yet drawn" in 1b and gives no numbering for that. In 1b-2 the rows are 1 and 2 (this session, Quit). 1b-3 adds No, and they are 1 to 3. 1c-2 adds the remembered row first, and they are the spec's 1 to 4 (decision D6).
6. **`/resume` in the chat cannot "print the line and change nothing".** Today `/resume` ends the chat and opens the session picker (`tui_cmd.rs:326` to `332`, the loop at `79` to `100`). A session of the other kind is shown in the picker with the refusal as its notice, and cannot be chosen (decision D10).
7. **"At each resume" records nothing new.** A resume across trust states is refused both ways, so a session's kind never changes. The record is written once, at the start of a session without the folder's files (decision D9).
8. **`-p --no-trust` needs no `--land`.** The spec says it "runs the lead alone". Today `-p` without `--land` or `--no-delegate` is exit 2, before the trust check (`launch.rs:249` to `252`). `--no-trust` counts as `--no-delegate` for that check (decision D8).
9. **The harness-copy line belongs to no step.** Section 3 gives `fusor: delegation is off: <reason in one line>. The lead works alone.` for a harness copy that cannot be made. The build order puts only the two lines for "no repository" and "no commit" in 2a, and step 3 does not list it. This plan leaves every other delegation-off reason as it is today.
10. **The launch question's key row is not given for an OpenAI key alone.** The spec shows `Enter an OpenAI key` for a missing OpenAI key. For `With an OpenAI key alone, no default fusion can run.` this plan uses `Enter an Anthropic key` (decision D22).
11. **The defaults question and a named model.** The spec says a pick "is saved and this session starts on it". With `--model` or `--sidekick-model`, or on a resume, the session cannot both keep the named model and start on the pick. The question is not asked then (decision D25).
12. **The no-terminal text.** Section 1 gives a shorter text for a launch with no terminal. The build order puts it in step 3. These parts leave today's text (`tui_cmd.rs:42` to `45`), which a test pins.
13. **The interim words of 1b-2 and 1b-3** (the two-row and three-row questions, the added refusal line, the home line before 1b-3) are this plan's, since the spec describes only the finished question. They are given in Tasks 7, 8 and 10. Once 1c-2 has merged, every word on screen is the spec's.

## Needs the owner

Each item is built to the default given. A changed answer touches the tasks named.

1. **R1: `fusor trust DIR` is exactly as today, and its trust is never checked for rules.** The spec had it also write a `folders` record, which made `-p` exit 3 in a folder a script re-clones each run, or one that gains an allow rule by a pull. Built: `dirs` first, and nothing checked. The other choice: the spec's first text, with a `Changed` entry for scripts. Tasks 15, 16, 19. Amends proposals 3 and 4.
2. **R1, a consequence: the `-p` text for a remembered folder with a new rule** no longer says `Run fusor trust to accept it`. That command would now trust the whole tree with no further check, which is more than "accept it" says. Built: `Run fusor there to review them, or pass --trust for this run.` Task 19.
3. **R2: no device or inode.** The residual risk is in the ruling above. The other choice: compare the inode only and accept a second question on some filesystems. Tasks 15, 19. Amends proposal 3.
4. **R3: a folder its group can write can be remembered.** Where the default mask is `002`, every directory a person makes is mode `775`, so the spec's first rule (`0o022`, the test `trust.rs:324` applies to its own file) would never offer the row there. Built: refuse `0o002` and another owner. Task 18. Amends proposal 3.
5. **R5: a folder's permission mode never loosens the person's own.** Built: when the person's own files (or a managed or `--settings` file) set a mode, a folder's mode is used only if it is as strict or stricter. When the person set none, a folder's mode applies once the folder is trusted, as today, and `acceptEdits`, `plan` and `dontAsk` are shown in the question as a rule. **The open point:** with no mode set by the person, a folder's `acceptEdits` is looser than the built-in `default`. The plan treats the question as the person's consent to it. The stricter choice is to refuse `acceptEdits` from a folder always; it removes the mode row for it and changes Task 2 and two tests.
6. **R6: `env` is not a rule.** One less thing to build. When something first applies a folder's `env`, it must come with rows in the question. Tasks 6, 12, 14, 15, 20. Amends proposals 1 and 4.
7. **R7: the order.** The first pull request a person notices (1b-2) asks only in a folder with no allow rule and no mode, offers no remembering, and says less than the finished question. Is that interim acceptable on `main`? No release is cut from it.
8. **From the review, each a small change to the spec:** the key step asks again for a refused key (Task 24); a folder's settings file must be a regular file of at most 1 MiB (Task 6); `not a git repository` is said only where there is no `.git` (Task 23); a refused `lead.model` or `sidekick.model` is named (Task 1); `fusor config report` says `remembered` or `new rules` (Task 19); the working directory in the first message is escaped in 1b-3 (Task 9).
9. **Before 1a, nothing blocks.** 1a rests on proposal 6. Its default lets a folder's `model` pick another, possibly costlier, model at the same destination with no line said. If the answer is "refuse outright", Task 1 shrinks.

10. **From the bot's findings: `fusor trust DIR` writes under a lock and from the file on disk.** It writes the same `dirs` entry as today. Two things differ. A file `~/.fusor/trust.lock` (mode 0600, empty) now sits beside `trust.json`. And an entry that this process loaded, and another process removed before the write, is no longer written back. Nothing removes an entry today, so no script can see the second. Built: yes to both. The other choice keeps `fusor trust DIR` on today's `update`, and then a `--forget` can be undone by a `fusor trust` that loaded a moment earlier. Task 15. Amends R1 in the letter, not in what a `dirs` entry means.

**Settled by a ruling, no longer open:** the settings writer and a linked file (R4: written through, as the spec says and as `setup.rs:345` does today).

## Which tasks hang on which proposal

The spec's list "Proposed with this spec, awaiting the owner" is not answered. Every task is planned to the proposal's stated default, as amended by lines 16 to 22. A changed answer touches the tasks named here and no others.

| Proposal | Tasks |
| --- | --- |
| 1. One Enter remembers an ordinary folder | 18 (the first row and where the mark starts). With "no row is ever marked": also 7 (the mark in 1b-2) |
| 2. Rules shown, no row marked; the keys that answer nothing | 3, 4 (the reader's rules); 14 (the second form) |
| 3. Remembered trust covers one folder | 11 (no on-demand load from a nested repository); 15 (the record); 18 (`row_one_refusal`) |
| 4. New rules ask again | 6, 12, 13 (the rules, the comparison, the guard); 15 (the stored rules and the cap); 19, 20 (the launch check, the `-p` stop, the change question) |
| 5. "No" starts a session without the folder's files | 9, 10, 11 (the session, `--no-trust`, the row, the home rule, the refused resume) |
| 6. One release, the destination rule first | 1; and the release is not cut before all ten have merged |
| 7. The defaults question | 26, 27 |
| 8. With no key, the interactive launch asks | 22 (the shared step); 24 (its use at launch) |
| 9. The lead works alone with one line | 21, 23 (the `-p` text and the two notes); 24 (the lead alone) |
| 10. The launch question | 25 |
| 11. `-p` with no `--land` holds | None. Today's exit 2 stays, and `p_without_land_flag_exits_2` pins it |
| 12, 14, 15 | None. Steps 4 and 6 and memory are not in this plan, but for the one escape of Task 9 |
| 13. Smaller changes | 26 (mode 0600 for a new settings file); 16, 17 (`--list`, `--forget`, `--trust PATH`); 8, 23 (the `/status` lines) |
| 16 to 22 | "Needs the owner", above |

## What is there today

- **The launch.** `main` sends a bare `fusor` to `tui_cmd::run` and `-p` to `headless::run` (`main.rs:138` to `150`). Both reach one function, `prepare_resuming` (`launch.rs:224`). Its order is: the `-p` prompt and `--land` (`233` to `253`); the permission mode flag (`254` to `266`); trust (`268` to `279`); settings (`281`); the budget (`289` to `301`); the sandbox switch (`305` to `319`); instruction files (`320`); keys (`331`); the session to resume (`340` to `346`); repository discovery (`350`); the models (`352` to `363`); the policy (`427` to `441`); prices (`446` to `454`); the sidekick's checks (`457` to `467`); each used provider's key (`485` to `490`); `.fusorignore` (`507` to `515`); delegation (`607` to `643`); the lead session (`674` to `693`); the on-demand loader (`719` to `720`).
- **Trust at launch.** `trust_cmd::for_run` (`trust_cmd.rs:55` to `83`) gives a `TrustView`. With `--trust` it is a grant for this run, made without reading `trust.json`; the root, the home directory and anything above home are refused with exit 3 (`62` to `66`). Otherwise it is the stored trust, and a broken file is exit 3 with its fix. An untrusted root is exit 3 (`launch.rs:272` to `279`). `-p` with no `--land` is exit 2 before that (`249` to `252`).
- **The trust file.** `TrustStore` (`trust.rs:120` to `127`) holds `dirs` and `content`. `parse` (`355` to `398`) reads those two keys and ignores any other top-level key. `save` (`241` to `253`) writes those two keys, so a key it does not know is dropped. `update` (`223` to `239`) starts from the process's own copy and adds what is on disk before it writes. Nothing in `trust.rs` is a lock: `write_atomic` (`418` to `447`) writes a temporary file and renames it, which keeps a reader from seeing half a file and does not keep two writers apart. A listed directory trusts everything below it: `state_for` compares with `starts_with` (`292` to `301`). `too_broad` (`308` to `310`) is the root, the home directory or above. The file and its directory must not be writable by others (`324`, `337`) and must be owned by the person (`341` to `344`). `fusor trust [DIR]` is the only writer (`trust_cmd.rs:12` to `50`).
- **Settings.** `load_settings` (`settings.rs:780` to `844`) reads the folder's three files only when given `TrustState::Trusted` (`809` to `813`). The three are `PROJECT_SETTINGS_FILES` (`772` to `776`). `sanitise` (`897`) drops what a folder may not set: `REPO_REFUSED_KEYS` (`105` to `129`), a mode outside `REPO_ALLOWED_MODES` (`134`), and the `env` names `is_refused_repo_env` refuses (`1060` to `1076`). `lead.model` and `sidekick.model` are Fusor keys (`72`, `73`) that a folder's `.fusor/settings.json` may set today. `model`, `fallbackModel`, `advisorModel` and `modelOverrides` are known keys for every scope (`316` to `327`). `MergedSettings::model` (`589`) returns the highest layer's value, and a folder's layers are above the person's. No production code reads a settings file's `env` block: `MergedSettings::env` (`568`) is called only by a test, and `user_env` (`580`) holds the person's own entries.
- **The models.** `choose_models` (`headless.rs:122` to `213`) takes the lead from `--model`, else `lead.model`, else `model`, else the default pairing. When the lead is named and the keys give no pairing it returns `ModelError::NoSidekick` (`191` to `200`), whose text is the misleading one (`92` to `96`). `default_pairing` (`pairing.rs:66` to `91`) knows three pairs. `NoPairing` has two texts (`36` to `52`). `Destination` (`fusor-provider/src/destination.rs:5` to `9`) is a provider and, at OpenRouter, a vendor.
- **The policy rebuild.** `policy_loader` (`headless.rs:558` to `582`) returns a closure that reads the settings files and builds the policy. Launch builds the first policy with it (`launch.rs:427` to `441`) and gives the same closure to the supervisor. `ensure_policy` (`fusor-supervisor/src/approvals.rs:304` to `338`) calls it again when a policy file's hash changes. When the closure returns an error, every task keeps the last good policy, the lead gets a `policy_rebuild_failed` event with the reason, and nothing is delegated or restarted until the files change again (`324` to `336`, `342` to `351`). A session with no supervisor never calls the closure again.
- **Instruction files.** `load_launch_instructions` (`instructions.rs:57` to `116`) loads the folder's files only when its `trust` argument says the root is trusted (`86`). `OnDemand` (`124`) loads nested files as paths are touched; its walk goes from the project root down to the touched path and does not look for a `.git` on the way (`253` to `267`). Launch builds it only for a trusted root (`launch.rs:719` to `720`). A sidekick's loader is built in `supervisor.rs:1908`.
- **Sessions.** A session's journal takes entries such as `ModeChanged` (`fusor-protocol/src/journal.rs:519`), which launch writes with `record_mode` (`launch.rs:118` to `131`). `has_supervisor_records` (`fusor-supervisor/src/reconcile.rs:47` to `51`) treats any entry other than `ModeChanged` as a sign the session delegated. `resumable` (`launch.rs:921` to `944`) refuses a session of another folder. The picker's rows are built by `choices` (`fusor-tui/src/resume.rs:386` to `444`); a row with a `notice` cannot be chosen (`523` to `528`).
- **The chat's terminal code.** `Input` (`fusor-tui/src/lib.rs:156`) is the process's one input queue; its reader thread starts at the first call of `events` (`234` to `326`) and is paused when the returned stream is dropped (`216` to `231`). `enter` (`423` to `434`) turns on raw mode and bracketed paste and sets a panic hook that restores the terminal. `leave` (`436` to `447`) undoes it. `restore_terminal` (`405`) is safe to call from anywhere. `resume::pick` (`resume.rs:584` to `647`) is the one list drawn before a chat: an inline viewport, keys from `input.events()`, erased when done. `tui_cmd::find` (`tui_cmd.rs:157` to `174`) waits on it beside SIGINT and SIGTERM and exits 130 after restoring the terminal. `PAUSE` is one second (`fusor-tui/src/approvals.rs:142`).
- **Setup.** `setup::run` (`setup.rs:103`) asks for each missing key with `ask` (`67` to `79`), tests it (`163` to `179`), stores typed keys (`243` to `260`), and writes the pairing with `write_pairing` (`341` to `372`). A new settings file gets mode 0644 (`369`). A linked file is written through the link (`345`). `credentials::write_whole` (`credentials.rs:144`) writes a temporary file and renames it.
- **Delegation off.** `UserRepo::discover` returns `GitError::Refused` with a sentence for a directory that is no work tree (`fusor-git/src/user_repo.rs:82` to `92`) and for a repository with no commit (`117` to `120`). Launch prints `fusor: delegation off: <reason>` once (`launch.rs:670` to `672`).
- **The rig.** `crates/fusor-tui/tests/terminal.rs` starts a real `fusor`, built with the `test-rig` features, in a pty (`2005` to `2095`). With `FUSOR_FAKE_PROVIDER` set, launch uses a scripted provider and checks no key (`launch.rs:476` to `484`). `Rig::shell` (`1965`) starts the program from a shell command.
- **The permission mode.** With no `--permission-mode`, launch takes the merged `permissions.defaultMode` (`launch.rs:402` to `413`, `settings.rs:557` to `565`). A folder's layers are above the person's, and for a scalar the higher layer stands (`settings.rs:1494` to `1495`). A folder may set `default`, `acceptEdits`, `plan` or `dontAsk` (`REPO_ALLOWED_MODES`, `134`). So a trusted folder's `default` or `acceptEdits` replaces the person's own `plan` today (Task 2).
- **Reading a settings file.** `read_object` (`settings.rs:865`) reads the whole file through `ReadFs::read`, which for the real filesystem is `std::fs::read` (`fs.rs:74`): links are followed and there is no limit. Today a folder's files are read only after trust.
- **Signals before a chat.** Nothing listens for SIGINT or SIGTERM before `cancel_on_signals` (`launch.rs:523`), but the picker's own listener (`tui_cmd.rs:157` to `174`). Setup's hidden prompt is `rpassword::prompt_password` (`setup.rs:67` to `79`).
- **Locks and safe opens elsewhere.** The sign-in record takes a lock file for a read followed by a write: `lock_within` (`fusor-code/src/chatgpt/store.rs:331` to `368`) creates `chatgpt-auth.lock` with mode 0600 and calls `File::try_lock` every 50 milliseconds until a wait runs out. `fusor-git` opens a file a folder controls with `O_NONBLOCK | O_NOCTTY | O_CLOEXEC` and then checks the open handle (`fusor-git/src/capture.rs:1105`). `fusor-config` has neither today, and it does not depend on `libc`.
- **How a rebuild already guards its own read.** `rebuild` (`approvals.rs:360`) hashes the policy files before and after it calls the closure, and keeps the policy only when the two agree. The first build of a launch (`launch.rs:427` to `441`) has no such check.
- **Who watches `trust.json`.** `hash_policy_files` lists it among the policy files (`fusor-policy/src/overlay.rs:319`), so a delegating session rebuilds its policy when the file changes. The rebuild does not read it.

## Decisions the spec leaves open

**The reader.**

- **D1. The reader lives in `crates/fusor-tui/src/ask.rs`** and draws as `resume::pick` does: an inline viewport on stdout, keys from `Input`. Reason: one terminal owner and one input queue for the process; a second reader of stdin would race the first.
- **D2. The question's text is drawn by the reader, above the rows, and counted with them** (changed in 1b-2's fix round; before, it was printed once as plain lines and only the rows and the footer were the live region). At the answer the rows and the footer are erased, the text stays, and one line says what was chosen. Reason: text printed outside the live region was lost when a resize moved or cleared that region, and the rows stayed answerable under a question nobody could read. A window too small for the whole question takes no answer (D5).
- **D3. A key takes effect only after 50 milliseconds with no other input.** The reader holds each key. Any event that arrives within 50 milliseconds of it voids both. Reason: it is the only way to make "keys that arrive together do nothing" true of the first key of a burst too.
- **D4. The pause is measured when Fusor receives the key.** A reader that the machine starves for more than a second could hand over a key pressed earlier. More than a second of delay on the line, as over a slow remote shell, does the same: a key pressed before the person saw the question can arrive after the pause. The typed-ahead drain and the burst rule still cover it unless it is one key alone. Reason: the kernel does not stamp keys. Noted, not fixed. **The pause starts again at every key that arrives inside it,** as the chat's prompts do, so it ends only after a second with no key. A held key and a line typed across the draw therefore answer nothing. **A repeat event never answers** and starts the pause again whenever it comes; only a press can be held or applied. **A paste** starts the pause again whenever it comes, as a repeat does. **Rows first shown by a resize** (a window too short or too narrow at the first draw, and grown later) get the pause again, and a key held from before is dropped.
- **D5. When the window is too short for the rows, no answer is taken.** The live region says `Make the window taller to answer.` Esc and Ctrl+C still work. Reason: a row the person cannot see must not be chosen.
- **D6. The question grows a row at a time, and its rows are always numbered from 1.** Two rows in 1b-2, three from 1b-3, the spec's four from 1c-2. Reason: correction 5; a gap in the numbers would be a puzzle, and no release is cut before 1c-2.
- **D7. The lines a trust question leaves are printed on stderr and also shown as the chat's first notes.** Reason: the chat's first screen pushes what is above it into the scrollback (`lib.rs:412` to `421`), and a person should still see that the session runs without the folder's files. Lane A's lines (the lead alone, a saved default) are printed on stderr only, and `/status` gives the reason delegation is off; that keeps the lanes apart.

**Trust.**

- **D8. `--no-trust` counts as `--no-delegate` for the `--land` check.** `--land` with it gets the note `fusor: --land has no effect with --no-trust`. In `-p` the flag says one line, `fusor: running without this folder's files; the lead works alone`. Reason: correction 8; the spec gives a line for the chat only.
- **D9. The record is a journal entry, `FolderFiles { loaded: false }`, written once when a session starts without the folder's files.** A session with no such entry was started with them. Reason: the journal already holds what a session was started under (`ModeChanged`), and a field in `SessionMeta` would change about thirty literals in seven crates.
- **D10. In the picker a session of the other kind shows the refusal as its notice.** `--resume ID` and `--continue` exit 2 with the line. Reason: correction 6.
- **D11. An on-demand load stops at a nested repository unless the trust covers a tree.** A tree is a `dirs` entry (`fusor trust DIR`) or `--trust`, whose own line says "and everything below it". A remembered folder and a session answer cover one folder. Reason: the spec keeps today's meaning for `fusor trust DIR`, and `--trust` "is as today".
- **D12. A `dirs` entry is looked up first and ends the lookup.** The order for a folder: a `dirs` entry at the folder or above it trusts it, with nothing checked and nothing written; else a `folders` record for it is checked for rules; else it is not trusted. Reason: ruling R1. `fusor trust DIR` keeps today's meaning exactly, in `-p` and in the chat.
- **D13. `--trust PATH` grants the folder, not PATH.** PATH only says which folder is meant. A PATH that does not exist is exit 2 with the system's error. Reason: the spec's words, "it lets a script say which folder it means".
- **D14. The home rule comes before the flags' question, not before `--trust`.** In the home directory, `--trust` is exit 3 as today; `--no-trust` runs; a bare `fusor` starts without the folder's files and says why; `-p` with neither flag is exit 3. Reason: the spec, and no `-p` exit code moves.
- **D15. `fusor trust --list` prints `PATH  COVERS  STATE`.** COVERS is `this folder` or `and everything below`. STATE is empty, `missing` or `new rules`. A path in both `dirs` and `folders` is one line. Reason: one line per path, as the spec says.
- **D16. A folder's rule that the policy would ignore still counts as a rule.** Reason: the question must not need the policy's parser to decide its form, and counting more can only ask more.

**The models.**

- **D17. The folder's `model` is judged inside `choose_models`, and its mode inside `settings_mode`.** `MergedSettings` gains `own_model`, the `model` of the highest layer that is not a folder's. Reason: the rule needs both leads, and `choose_models` is where a lead is worked out for `-p`, the chat and `fusor config report`.
- **D18. `NoPairing`'s two texts stay.** The new `-p` text for no key is printed by launch. Reason: `fusor setup` prints `NoPairing` (`setup.rs:263` to `273`) and tests pin it.
- **D19. A "no work tree" and a "no commits" refusal become two variants of `GitError`,** with today's sentences as their text. Reason: launch must tell them apart without matching on words, and the recorded `fusor.delegation` status must not change. "No work tree" is given only where the project root holds no `.git` (Task 23).
- **D20. `fusor.delegation` in `-p`'s JSON keeps its text.** Only the stderr line changes. Reason: scripts read the JSON.
- **D21. An answer to a pre-chat question lasts for the process.** `/clear` and `/resume` do not ask again. Reason: the spec says so for trust; one rule for all.
- **D22. The key row names the provider whose key is missing.** For an OpenAI key alone it is `Enter an Anthropic key`. Reason: correction 10; an Anthropic key is what gives the default fusion.
- **D23. Rates are printed as `$4/$20`:** the base input and output rates per million tokens, with no decimals for a whole number and at least two otherwise. Reason: the spec's examples.
- **D24. In a session that cannot delegate, a row of the launch question names the lead alone.** Reason: a row must say what will run.
- **D25. The defaults question is asked only at the first chat of a process, for a new session, with no `--model` and no `--sidekick-model`.** Reason: correction 11.
- **D26. A new destination's question reads `A ✦ B sends code to X as well as Y.`** X is every destination of the row that the pair in use does not have; Y is every destination of the pair in use. Reason: the spec's one example, said for every case.
- **D27. A settings file that cannot be written for another reason says `Not saved: ~/.fusor/settings.json: <the system's error>. Fusor will ask again next time.`** Reason: the spec gives the text for one cause only.
- **D28. The path `~/.fusor/…` in a line is the real path with the home directory written `~`.** Reason: `FUSOR_HOME` can move it.

## The design the parts share

### The one function that shows a folder's text

`crates/fusor-tui/src/ask.rs`:

```rust
/// A string a folder controls, made safe to print: each control character (newline and
/// tab included, and the escape that starts a sequence), each Unicode direction mark and
/// each character that draws nothing becomes `?`. Nothing is cut.
pub fn shown_safely(text: &str) -> String;

/// `shown_safely`, with at most one combining mark after a character and at most 80
/// characters. A rule that is cut ends with `… (+N more)`.
pub fn shown_rule(text: &str) -> String;
```

A control character is `char::is_control`. The direction marks are U+061C, U+200E, U+200F, U+202A to U+202E and U+2066 to U+2069. The characters that draw nothing are Unicode's Default_Ignorable_Code_Point set (U+00AD, U+034F, U+061C, U+115F to U+1160, U+17B4 to U+17B5, U+180B to U+180F, U+200B to U+200F, U+202A to U+202E, U+2060 to U+206F, U+3164, U+FE00 to U+FE0F, U+FEFF, U+FFA0, U+FFF0 to U+FFF8, U+1BCA0 to U+1BCA3, U+1D173 to U+1D17A and U+E0000 to U+E0FFF), and with them U+2028, U+2029, U+FFF9 to U+FFFB and U+2800. The direction marks are all in that set. The ranges are written out in `ask.rs`, and no crate is added. So `Bash(git status)` and the same rule with a zero-width space in it draw differently. A path that is not UTF-8 is converted with `to_string_lossy` first. `lib.rs` exports both. Every line that names the folder goes through `shown_safely`: the question, the lines it leaves, the `-p` and `--trust` lines, the resume lines, `fusor trust` and its two flags, and the reason in a delegation-off line. Text is made safe only when it is shown. It is stored and compared as it is.

**A rule never looks shorter than it is.** `shown_rule` adds two things to `shown_safely`.

- **One combining mark per character.** A combining mark that follows another combining mark becomes `?`, so a stack of accents takes a column for each and cannot hide a tail. A combining mark is a character the `unicode-width` crate gives no column, which `fusor-tui` already depends on. The conjoining Hangul vowels and finals (U+1160 to U+11FF, U+D7B0 to U+D7FF) take no column either, but they are letters and are left alone. A path keeps its marks.
- **The cut is marked.** A rule shows at most 80 characters, counted as `char`s after the replacements above. A longer rule ends with a marker Fusor writes, `… (+N more)`, where N is the count of characters not shown. The marker is outside the 80. So two rules that differ only after character 80 do not look like a whole rule, and they look different from each other when their lengths differ. Two cut rules of the same length that differ only in the hidden part still draw the same. A later part shows the full rule on request; this part does not.

### The list reader

One component reads every question of these steps: the trust question, the change question, the launch question, the defaults question and its second question.

```rust
pub struct Question {
    /// Drawn above the rows, wrapped like them and counted with them. The caller has made
    /// these lines safe.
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
    /// The reason is drawn on its own line under the label.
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
    /// How many lines the question takes when it is wrapped to this width.
    pub fn height(&self, width: u16) -> u16;
    /// Whether a window of this size shows every wrapped line.
    pub fn fits(&self, width: u16, height: u16) -> bool;
    /// Whether keys still wait, and the same as a setter that says a redraw is due.
    pub fn waiting(&self, now: Instant) -> bool;
    pub fn mark_waiting(&mut self, now: Instant) -> bool;
    pub fn lines(&self, fits: bool) -> Vec<Line<'static>>;
    /// Called after each draw: rows that a draw has just shown for the first time since
    /// they were hidden get a pause of their own.
    pub fn settle(&mut self, now: Instant);
}

/// Asks on this process's terminal. An error, or the end of input, is for the caller to
/// treat as `Interrupt`.
pub async fn ask(question: Question, input: &mut Input) -> std::io::Result<Answer>;
```

**How `ask` runs.**

1. If stdin or stdout is not a terminal it returns `Answer::Interrupt` and reads nothing. No caller reaches it that way: `tui_cmd::run` has already exited 2 (`tui_cmd.rs:41` to `47`).
2. (Removed in 1b-2's fix round: the text is no longer printed before the rows. It is part of what step 5 draws.)
3. It calls `crate::enter()`: raw mode, bracketed paste on, and the panic hook that restores the terminal.
4. **It throws away input that was waiting,** before it makes the viewport. While `fusor_tools::poll_input(&stdin, Duration::ZERO)` says there is input, it reads up to 1,024 bytes from file descriptor 0 and drops them. The reader thread is not running then: it starts at the first `input.events()`, and between questions it is paused. A reader that is still leaving a read is waited for, up to `READER_WAIT`, the bound a chat uses when it lets go of input; after that the drain fails and so does `ask`. The drain comes first because making an inline viewport asks the terminal where the cursor is, and that read may take waiting bytes itself.
5. It makes an inline viewport as tall as the question is when wrapped to the window's width (`Asking::height`, which counts the text, a blank line, the rows, a blank line and the footer), and draws. Each draw asks `Asking::fits` with the size of the area it has. **On any change of the window's size** the reader trusts nothing it drew before: where a terminal moves or rewraps old lines is its own business. It clears the window, makes the viewport again at the top and draws everything it owns, the text included. A window with too few rows for every wrapped line gets `Make the window taller to answer.` A window under 40 columns gets `Make the window wider to answer.`, wrapped to the window when it is narrower than those words (`Asking::wanted`).
6. It takes the time of the first draw as the start of the pause. Only then does it call `input.events()`. After every later draw it calls `settle` with the time.
7. It loops on three things: the next event, a 10 millisecond tick while a key is held or the footer says keys wait, and the 100 millisecond check of the window's size that `pick` makes (`resume.rs:606`, `632`). It redraws on `Step::Redraw`, and when `mark_waiting` says the footer's words changed.
8. At `Done`, or at an error, or at the end of the stream, it erases the rows and the footer (the whole region when the question was not on screen) and calls `crate::leave(false)`. It leaves on every path out of the function: a guard value made before `enter` calls `leave` when it is dropped. That covers a return, an error, and a caller that drops the future before it ends: raw mode goes off, bracketed paste goes off and the cursor is shown.

**The rules `Asking` keeps.** They hold for every question.

| Input | What it does |
| --- | --- |
| Ctrl+C | `Done(Interrupt)` at once: inside the pause, inside a burst, with a key held |
| A key release | Nothing at all. It does not void a held key, does not count as the event before the next key, and does not restart the pause |
| A key inside the pause | Nothing. **The pause starts again from that key.** The pause first runs for `PAUSE` from the draw |
| A repeat event (`KeyEventKind::Repeat`), at any time | Nothing. The pause starts again |
| A paste | Nothing. It voids a held key. **The pause starts again from the paste,** whenever it comes, inside the pause or long after it |
| A key that arrives less than 50 milliseconds after the last event | Nothing. It voids a held key |
| Any other key press | It is held. `on_tick` applies it once 50 milliseconds pass with no other event |
| A resize | `Redraw` |
| A draw that shows the rows after a draw that could not | The pause starts again, and a held key is dropped |

**The pause is a quiet second, not a fixed one.** The chat's own prompts work this way (`crates/fusor-tui/src/app.rs:213` to `216`): every key restarts the wait, a swallowed one too. So a held Enter that repeats every 90 milliseconds answers nothing however long it is held, and a line typed blind across the draw, ending in Enter, answers nothing. Only a key press that comes after a second with no key can be held and applied. Once that second has passed, the keys that follow count as they come: a move, then Enter, is two keys and no second wait. Only an event of kind `Press` is ever held: a terminal that reports repeats sends them as `Repeat`, and a repeat is a held key by definition.

A held key, once applied: Up and Down move the mark over the rows that are offered; from no mark, Down goes to the first offered row and Up to the last. A digit moves the mark to its row if that row is offered, and chooses nothing. Enter gives `Done(Row(marked))`; with no row marked it does nothing. Esc gives `Done(Esc)`. A letter does nothing. When `fits` is false only Esc and Ctrl+C do anything. Rows that a resize shows for the first time are new to the person, so they get the pause again.

**The reader wraps, and never clips.** A question must be answerable in a window of 80 columns, and a row can carry a reason of 126 columns.

- A line wider than the window is wrapped at its last space, by display width, so a wide character counts as two columns. The space at a break is not drawn. A word wider than the room is broken where the room ends. Nothing else is dropped.
- A row's label starts after the mark and the number (`❯ 1. `). Its continuation lines start at the label's text column. The reason a row is not offered has a line of its own under the label, at that column, and so has the detail. The footer wraps from the left edge.
- `fits` counts the wrapped lines. It is false when the window has fewer rows than they need, so no answer is taken unless every wrapped line is on screen.
- The floor is 40 columns. Below it the question is not drawn, and the one line is `Make the window wider to answer.` Wrapped that hard the rows could not be read. At 40 columns and more, width alone never refuses an answer.

**The footer says when keys wait.** While the pause is running the footer is drawn dim and starts with `keys active in a moment · `, the words the chat's own prompts use for their wait. When the quiet second ends, a tick redraws the footer as the caller wrote it. A key or a paste that starts the pause again brings the words back. So a person who taps Enter twice in a second sees why nothing happened. The height is counted with the longer footer, so it does not change when the wait ends.

So in a folder with rules the least that trusts it is a move, then Enter, each on its own, after the rules were on screen for a second in which no key came.

**How it is tested without flakiness.**

- **Each later part asserts that its own question fits 80 columns by 24 rows:** `Asking::fits(80, 24)` on the question it builds, with its longest reason and label.
- **Unit tests drive `Asking` with instants they make up.** No test sleeps and no test opens a terminal. The clock is the `now` argument. The key source is the events the test passes.
- **A few tests use a real pty,** through the rig. **No pty test waits a fixed time before a key that must count.** Each waits on what the screen shows: it sends a key only after the footer is on screen, and sends the next key only after the redraw shows what the last one did (the mark on its new row).
- **Two rig-only variables set the two times.** They are read only in a build with the `test-rig` feature and debug assertions, as `FUSOR_RIG_STALL_READER` is (`lib.rs:253` to `256`): `FUSOR_RIG_ASK_PAUSE_MS` and `FUSOR_RIG_ASK_BURST_MS`.
  - A test of an answer that must be taken sets the pause to 0, so it never depends on a sleep being long enough.
  - A test of the pause sets it to 30,000, presses Enter, sees that nothing happened, and ends with Ctrl+C.
  - A test of the burst sets the burst time to 30,000.
- **Typed-ahead input** is tested through `Rig::shell` with the pause set to 0: the shell sleeps for a second before it starts `fusor`, and the test writes Down at once, in a question with no row marked, so the key is waiting when the question is drawn. With the pause at 0, only the drain stands between that Down and a mark on the first row, so the test asserts that no mark appears, and it fails if the drain is removed. A typed-ahead Enter would prove nothing: the terminal is still in cooked mode when it is typed, so it arrives as Ctrl+J, which the reader ignores with or without the drain.

### The pre-chat seam

A new file, `crates/fusor-code/src/prechat.rs`, built by 1b-1. It holds what an interactive launch keeps between the start of the process and each chat, and it is the one thing both lanes hang their answers on.

```rust
/// What an interactive launch holds before a chat opens. One for the life of the process.
pub(crate) struct Prechat {
    signals: Signals,
    // Lane B adds `pub folder: Option<first_run::Folder>` here (1b-2).
    // Lane A adds `pub models: Option<launch_plan::Answered>` last (2a-2).
}
/// What a launch needs to ask: `None` in `-p`.
pub(crate) struct Asker<'a> { pub pre: &'a mut Prechat, pub input: &'a mut Input }

impl Prechat {
    /// Saves the terminal's settings and starts the one listener for SIGINT and SIGTERM.
    pub(crate) fn new() -> std::io::Result<Self>;
    /// Asks one question with `fusor_tui::ask::ask`. An error is printed and is `Interrupt`.
    pub(crate) async fn ask(&mut self, question: Question, input: &mut Input) -> Answer;
    /// Runs work that reads the terminal in cooked mode, or waits on the network or on
    /// git, on a blocking thread. Typed-ahead input is thrown away first.
    pub(crate) async fn cooked<T: Send + 'static>(&mut self, work: impl FnOnce() -> T + Send + 'static) -> T;
    /// The chat's own handler has taken over (`cancel_on_signals`).
    pub(crate) fn hand_over(&self);
    /// Another launch follows (`/clear`, `/resume`): the listener is armed again.
    pub(crate) fn take_back(&self);
}
```

- **One listener for the whole time before a chat.** Tokio's handler for a signal stays installed for the life of the process once any listener is made. So from the first question on, a signal that nothing is waiting for would be swallowed. `Prechat::new` therefore starts one task that waits for SIGINT and SIGTERM. While the pre-chat state is armed, that task calls `fusor_tui::restore_terminal()`, puts back the terminal settings saved in `new`, and exits the process with 130. This is what the second signal does in a chat today (`headless.rs:1214` to `1218`). It covers every gap: a question, a hidden key prompt, a key's test over the network, git's one call, and the plain code between them.
- **Armed and handed over.** The state is armed from `new`. `prepare_resuming` calls `hand_over` on the line after `cancel_on_signals` succeeds (`launch.rs:523`), when the chat's own handler has taken over. If `cancel_on_signals` fails, the listener is still armed for the error exit. No session exists before that line, so an exit there loses nothing. **Nothing takes the listener back when a chat ends.** After `fusor_tui::run` returns, `chat` still ends the run, prints what was held and finishes the plan, which may wait for a sign-in refresh. The chat's handler keeps the signals through all of that, exactly as before this part: one signal there only cancels, the summary is printed and the chat's exit code stands. `tui_cmd::run` calls `take_back` in its loop only when another launch follows, after `chat` has returned, so the picker and the next launch of `/clear` and `/resume` are covered again. After the last chat it is never called. When the picker that `/resume` opens is cancelled, or has nothing to offer, the program ends with no further launch, so `run` calls `hand_over` before it leaves the loop: a signal during that exit does what it did before this part, and the exit code stands.
- **The saved settings.** `new` reads the terminal's settings with `rustix::termios::tcgetattr` on stdin. The listener's task and `cooked` put them back with `tcsetattr`. This is what a hidden prompt needs: it turns echo off, and `restore_terminal` only undoes raw mode. `crates/fusor-code/Cargo.toml` gains the `termios` feature on its `rustix` line. `rustix` is already in the lock file, and a feature adds no line to it. If the feature needs a crate the lock lacks, stop and tell the lead.
- **Typed-ahead input before a cooked prompt.** `cooked` calls `tcflush` on stdin for the input queue before it runs its work. So a second Enter pressed after the trust answer cannot skip the first key prompt.
- **Ctrl+C at a question** is a key in raw mode, so `ask` returns `Interrupt` and the caller says what the question's Quit row says. A SIGINT or SIGTERM from outside is the listener's.
- **The signatures change once, in 1b-1.** `prepare`, `prepare_resumed`, `prepare_in` and `prepare_resuming` (`launch.rs:187` to `229`) take `Option<Asker<'_>>`. `headless::run` passes `None` (`headless.rs:487`). `tui_cmd::run` makes the `Prechat` after the runtime is built (`63` to `72`), and `chat` passes `Some(Asker { pre, input })` at its two calls (`213` to `216`). In 1b-1 `prepare_resuming` uses it for `hand_over` only. `find`'s own listener (`tui_cmd.rs:157` to `174`) stays; when the picker is up both fire, and both restore the terminal and end with 130.

**Every way out of a question restores the terminal.**

- **An answer, an error, a closed terminal:** `leave(false)` at the end of `ask`.
- **A panic:** the hook `enter` sets (`lib.rs:428` to `432`).
- **A signal:** the listener above.

### The trust decision

A new file, `crates/fusor-code/src/first_run.rs`, built from 1b-2 on, holds what a launch decides before it loads anything from the folder.

```rust
/// What this process decided about the folder. Made once; `/clear` and `/resume` keep it.
#[derive(Clone)]
pub(crate) enum Folder {
    /// The folder's files load.
    With(Trusted),
    /// A session without the folder's files. From 1b-3 on.
    Without,
}
#[derive(Clone)]
pub(crate) struct Trusted {
    /// What the loaders ask.
    pub view: TrustView,
    pub how: How,
    /// Whether the trust covers repositories below the folder (D11). Read from 1b-3 on.
    pub tree: bool,
    /// The rules accepted, for the guard. From 1b-4 on. `None` for a folder trusted
    /// through a `dirs` entry, which is never checked (R1).
    pub accepted: Option<Arc<Accepted>>,
}
#[derive(Clone, Copy)]
pub(crate) enum How { Remembered, Session }

/// For `-p`: never asks.
pub(crate) fn unattended(process: &Process, args: &RunArgs) -> Result<Folder, u8>;
/// For the chat: asks when it must.
pub(crate) async fn attended(process: &Process, args: &RunArgs, asker: Asker<'_>) -> Result<Folder, u8>;
```

`tui_cmd::run` calls `attended` once, before its loop and before any session is looked for, and keeps the answer in `Prechat.folder`. `prepare_resuming` takes it from there for the chat, and calls `unattended` for `-p`, in the place where `trust_cmd::for_run` is called today (`launch.rs:270`).

**The views.** What `Trusted.view` is, by how the folder is trusted:

| Trusted by | `view` | `how` | `tree` | `accepted` |
| --- | --- | --- | --- | --- |
| `--trust` | `TrustView::run_grant_only(folder)`, as today (`trust_cmd.rs:71`) | `Session` | true | the rules at launch (from 1b-4) |
| A `dirs` entry, the folder's or one above (`fusor trust`) | `store.view()`, as today | `Remembered` | true | `None`: nothing is checked (R1) |
| The question's "this session" row | `TrustView::run_grant_only(folder)` | `Session` | false | the rules the question drew (from 1b-4) |
| A `folders` record (the remembered row, 1c-2) | `TrustView::run_grant_only(folder)`. Never `store.view()`: that view holds `dirs` only, and with it no folder instruction file would load (`instructions.rs:86`, `launch.rs:719`) | `Remembered` | false | the rules the launch check counted, each of which the record holds (Task 19) |

**A session without the folder's files** (1b-3). `prepare_resuming` honours `Folder::Without` in every place that reads the folder:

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
| The first message (`fusor-agent/src/prompt.rs:76` to `82`) | the working directory as written | the working directory escaped, in every session (Task 9) |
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

A new file, `crates/fusor-config/src/accepted.rs`. 1b-2 builds the reading; 1b-4 builds the comparing.

```rust
/// One thing a folder's settings would let Fusor do without asking.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// One entry of `permissions.allow`, as the file holds it.
    Allow(String),
    /// `acceptEdits`, `plan` or `dontAsk`, in Fusor's own spelling. `default` is no rule.
    Mode(&'static str),
}

/// A folder's rules, read from its three settings files and applied to nothing.
pub struct FolderRules { /* the rules of each file, in the order of PROJECT_SETTINGS_FILES */ }
impl FolderRules {
    /// The canonical form: no duplicates, sorted by kind and then by bytes. All three
    /// files count, `.claude/settings.local.json` included (the spec's line 38).
    pub fn counted(&self) -> BTreeSet<Rule>;
    /// Each rule once, with the highest-precedence file that holds it, for a question:
    /// the mode first, then every bare name, every wildcard rule, every path rule, and
    /// the specific rules (the spec's line 39).
    pub fn shown(&self) -> Vec<(Rule, &'static str)>;
}

/// Reads the three files. Each is cleaned as its own scope, so what a folder may not set
/// is gone before a rule is counted. A file that does not parse carries nothing.
pub fn folder_rules(paths: &ConfigPaths, fs: &dyn ReadFs) -> FolderRules;

/// The rules in `now` that are not in `accepted`. Empty means "the same rules or fewer".
pub fn new_rules<'a>(now: &'a BTreeSet<Rule>, accepted: &BTreeSet<Rule>) -> Vec<&'a Rule>;
/// The rules in `accepted` that `now` no longer has.
pub fn removed_rules<'a>(now: &BTreeSet<Rule>, accepted: &'a BTreeSet<Rule>) -> Vec<&'a Rule>;
```

- **No `env`.** A folder's `env` entries are parsed and kept, and nothing applies them: `MergedSettings::env` (`settings.rs:568`) is called only from tests, and `user_env` (`580`) holds the person's own entries only (`1448` to `1455`). So they are not rules (R6), and `fusor-config` needs no hashing.
- `folder_rules` uses `read_object` (`settings.rs:865`) and `sanitise` (`897`), which become `pub(crate)`. It builds no `MergedSettings` and applies nothing.
- **The read is bounded** (Task 6). `read_object` today is `fs.read` (`settings.rs:871`), which is `std::fs::read` (`fusor-config/src/fs.rs:74`): it follows links and has no limit. The question reads these files before the folder is trusted, so a `.claude/settings.json` that links to a FIFO or to `/dev/zero` would hang the launch or exhaust memory. For a folder's scope, `read_object` reads through a new `ReadFs::read_bounded`: what the path opens, links followed, must be a regular file of at most 1 MiB, or the read is an error in the report and the file carries nothing. The file is opened once, without blocking, and both checks and the read are made on that one open handle (Task 6). The bound sits in `read_object`, which `folder_rules` and `load_settings` share, so the rules shown and the rules applied cannot differ.
- The mode that would apply is that of the first of the counted files, in the order of `PROJECT_SETTINGS_FILES`, that sets one. A rule the policy would ignore still counts (D16), and so does a mode that Task 2 would refuse: counting more can only ask more.
- One function builds the canonical form and one compares. The first question, the launch check, the change question, the guard and `fusor trust --list` all call them.
- **All three files count, always** (1b-4, the spec's line 38). No git command is run for the trust decision: git's answer at one moment does not say who owns `.claude/settings.local.json` later (a checkout adds it, a link or a submodule holds it, a case-folding filesystem tracks it under another name). `crates/fusor-git` is not touched.
- **The order of `shown`** (1b-4, the spec's line 39) is Fusor's and not the folder's: every bare tool name (Bash, then by name), then every rule whose pattern holds a wildcard (Bash, then the shorter pattern, then by text), then every path rule (by tool, then by text), then the specific rules (Bash first, otherwise in the files' order). `breadth(rule) -> Breadth` (`Bare(name)`, `Wild`, `Path`, `Specific`) is public, so a question can draw every rule of the first three kinds and cap only the fourth. The wildcards are `*`, `?`, `[` and `{`, the ones the policy's matchers honour. A path rule is one with a pattern for `Read`, `Glob`, `Grep`, `LSP`, `Edit`, `Write` or `NotebookEdit`: the policy matches `Read` and `Edit` by path and those two names cover the rest.

```rust
// first_run.rs, from 1b-4
pub(crate) struct Accepted {
    /// From all three settings files.
    pub rules: BTreeSet<Rule>,
    /// `--trust` accepted them with no question, so the guard's lines say to run
    /// without the flag.
    pub by_flag: bool,
    /// Set once delegation has started: from then a refused rebuild is told to the
    /// person; before, the launch reports it in its one line.
    pub started: AtomicBool,
}
/// The accepted rules: `drawn` when a question drew them, else read now (`--trust`).
pub(crate) fn accept(paths: &ConfigPaths, fs: &dyn ReadFs, drawn: Option<&FolderRules>) -> Accepted;
```

**The rules accepted are the rules shown.** After a question, `accept` takes the `FolderRules` that the question drew. It does not read the folder again and runs no command. It calls `counted`. A rule that lands while the question is up (a pull in another terminal) is therefore not accepted, and the launch's next load of the folder's settings meets the guard below.

### The guard during a session

`LoadOptions` (`headless.rs:540` to `552`) gains two fields:

```rust
/// The rules accepted at launch. `None` when the folder's files are not loaded, and for
/// a folder trusted through a `dirs` entry.
pub accepted: Option<Arc<Accepted>>,
/// Tells the person, once for each distinct set of new rules.
pub told: Arc<dyn Fn(&str) + Send + Sync>,
```

**The check and the load use one read of each file.** A check that reads the folder's files, followed by a `load_settings` that reads them again, would be two reads. A checkout or another writer could add an allow rule between them: the check would pass, and the policy would apply a rule the person never accepted. The hashes that `rebuild` takes before and after (`approvals.rs:360`) make that harder during a session and do not cover a launch's first build. So two things are built (1b-4):

```rust
// fusor-config/src/fs.rs
/// Reads each path once. Every later read of that path, bounded or not, gets the bytes
/// or the error the first read gave. The other operations pass through.
pub struct OnceFs<'a> { /* the inner `ReadFs`, and what each path gave */ }
impl<'a> OnceFs<'a> { pub fn new(inner: &'a dyn ReadFs) -> Self; }

// fusor-code/src/first_run.rs
/// The settings for a launch. With accepted rules, the folder's rules are counted and
/// the settings are merged from one read of each file.
pub(crate) fn load_checked(
    paths: &ConfigPaths, fs: &dyn ReadFs, trust: TrustState, flag_file: Option<&Path>,
    accepted: Option<&Accepted>,
) -> Result<(MergedSettings, ParseReport), GainedRule>;
```

`load_checked` makes one `OnceFs` over `fs`. When `accepted` is given it counts `folder_rules(paths, &once).counted()` and calls `new_rules`; any new rule is `Err(GainedRule)`, but for a mode stricter than the accepted one, which is not new (`mode_is_stricter`; no mode is `default`; `plan` and `dontAsk` are not comparable, so that pair is new). Then it returns `load_settings(paths, &once, …)`. Both calls read through the same `OnceFs`, and both go through `read_object` and `sanitise`, so the rules that were checked are the rules that are merged. The `OnceFs` lives for one call: the next call reads the files afresh. With `accepted` `None` it is `load_settings` as today.

**From 1b-4 on, a launch that holds accepted rules loads the folder's settings through `load_checked` and no other way.** There are two such loads, and 1c-2 adds a third:

- **The launch's own load** (`launch.rs:281`). The permission mode comes from this load (`402` to `413`), not from the policy build, so it needs the check as much as the allow rules do.
- **`policy_loader`'s closure,** in place of its `load_settings` call (`headless.rs:566`), at the first build and at every rebuild.
- **`fusor config report`** for a remembered folder (Task 19).

In the closure, a `GainedRule` calls `told` with the spec's line and returns `Err("this folder's settings gained a rule you have not accepted".into())`. The supervisor then takes the path it takes today for a failed rebuild (`approvals.rs:324` to `336`): the last good policy stays, the lead is told, and nothing is delegated or restarted until the files change again. When they change back, the closure succeeds and the rebuild goes through.

```
This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor to review the new ones.
```

- In `-p`, `told` prints it on stderr with the `fusor: ` prefix.
- In the chat, `told` sends it down a channel. `FirstRun` (below) holds the receiving end, and the chat's loop (`lib.rs:1095`) gains one arm that writes each line as a note.
- **A launch can meet the guard,** at its own load or at its first build, in three cases: a rule landed while the question was up; a rule landed between two of the launch's loads; or the person ran `/clear` after the folder gained a rule (the answer is kept for the process, D21, so the new launch still holds the old accepted rules). Then `told` is not called. The launch prints this and exits 2, at either place; at the first build it stands where the closure's error is printed today (`launch.rs:438` to `441`):

```
fusor: this folder's settings gained a rule you have not accepted. Run fusor again to review it.
```

- **The same stop at the start of delegation.** The supervisor builds the policy again as it starts. A rule that lands between the launch's first build and that one is `SupervisorError::Policy` with the guard's reason, and `start_delegation` prints the same one line and exits 2. `told` is not called before delegation has started (`Accepted.started`), so a launch that stops says one line.
- **Where `--trust` gave the trust** (`Accepted.by_flag`), running the same command again would accept the new rule unseen. The launch's line then ends `Run fusor without --trust to review it.`, and the line a session is told says `Restart Fusor without --trust to review the new ones.`
- **A folder trusted through a `dirs` entry has no guard** (R1): `accepted` is `None`, and a rebuild applies what the files say, as today.
- With `--trust` nothing was drawn, so `accept` reads the folder, and the launch's own load reads it again a moment later. A rule that lands between those two is refused with the same line and exit 2. It is not applied.
- The policy crate is not touched. The check reads files and returns an error from a closure the supervisor already calls.

`TuiLaunch` gains one field for lane B, `first_run: FirstRun`, with `Default` (1b-2):

```rust
pub struct FirstRun {
    /// `/status`'s trust line.
    pub trust: String,
    /// Lines the launch said about trust, shown as the chat's first notes (D7).
    pub notes: Vec<String>,
    /// Lines the launch's policy loader says later. From 1b-4.
    pub told: Option<mpsc::UnboundedReceiver<String>>,
}
```

`Chat::start` writes `notes` with `app.transcript.note` where it writes `cache_note` (`lib.rs:647`, `688`). Lane A's one field is separate: `TuiLaunch.delegation_off: Option<String>`, why delegation is off, for `/status` (2a-1). `tui_cmd::chat` fills it from `Launch.delegation` (`launch.rs:151` to `152`), which already holds `off: <reason>`.

### The trust file

`trust.json` gains one top-level key. `dirs` and `content` are as today, and so is everything `fusor trust DIR` writes (R1).

```json
"folders": {
  "/Users/you/src/app": {
    "rules": [
      ["allow", "Bash(npm run deploy:*)"],
      ["mode", "acceptEdits"]
    ]
  }
}
```

- **The key** is the folder's canonical path, as `dirs` entries are written. It must pass the checks `parse` makes of a `dirs` entry (`trust.rs:365` to `377`): absolute, resolved, not too broad. A record that fails makes the whole file corrupt, as a bad `dirs` entry does.
- **`rules`** is the canonical form. An empty list is "accepted with no rules". **A record with no `rules`, or one that is not a list of well-formed rules, makes the file corrupt.** It is never read as "nothing recorded": that reading would record the folder's current rules with no question.
- **Nothing else is recorded:** no device and no inode (R2).
- **The cap:** 200 rules and 16 KiB of rule text (the bytes of each allow text). `TrustStore::remember` refuses more with a new `TrustError::TooManyRules { dir, count }`.
- **This build reads an old file:** no `folders` key gives an empty map. Nothing else changes.
- **An older build reads a new file:** `parse` ignores `folders`. If that build rewrites the file, the key is dropped, and this build asks again. The spec accepts that.
- **Every write applies one change to what is on disk, under a lock.** Today `update` (`trust.rs:223` to `239`) starts from this process's copy and adds what is on disk to it, and `trust.rs` has no lock. That was safe while `fusor trust DIR` was the only writer, its copy was milliseconds old, and nothing removed an entry. Now `--forget` removes entries, and `attended` loads the store and then waits on a person. A copy that is minutes old, or one that is milliseconds old beside a `--forget`, would write a forgotten entry back: store A loads a `dirs` entry for X, store B forgets X, A trusts Y and writes X again. And two writers that finish together would each read the old file, and the second rename would drop the first one's change. So `update` changes, for all three collections:
  - It takes the lock. It reads the file. It starts from what it read: an empty store when there is no file. It applies its one change, writes, releases the lock, and adopts what it wrote. This process's earlier copy of `dirs`, `content` and `folders` is not looked at. On an error nothing is written and the store stays as it was.
  - Every writer goes through it: `trust_dir`, `trust_content`, `remember`, `forget` and `narrow`. No other code calls `save`.
  - **The lock** is the sign-in record's pattern (`chatgpt/store.rs:331` to `368`), written again in `trust.rs`, since `fusor-config` cannot call `fusor-code`. The file is `trust.lock` in the Fusor home, made with mode 0600 when missing, after the directory is made with mode 0700. `File::try_lock` is tried every 50 milliseconds for 5 seconds. Then the write fails with a new `TrustError::Busy { path, waited }`, whose text is `waited 5 seconds for the lock on <path>`. The lock is released when the write returns, on every path.
  - **Readers take no lock.** `load` and `lookup` read a file that a rename replaced whole, as today.
  - **`narrow`** is the write a launch check makes when rules were removed (Task 19). Under the lock, when the file still holds a record for the folder, it keeps of that record only the rules that are also in the given set. It never adds a rule and never makes a record. So a folder that another terminal forgot stays forgotten, and a rule the person never accepted cannot enter the record this way.
  - **What the lock does not do.** A command that holds `trust.lock` open and locked makes each write fail after 5 seconds: nothing is remembered and nothing is forgotten, and Fusor says so. Such a command could also write `trust.json` itself (the spec's open question 1). No policy rule is added for the lock file; `crates/fusor-policy` is not touched.
- **Other sessions see the write.** `hash_policy_files` covers `trust.json` (`fusor-policy/src/overlay.rs:319`). So each remembered answer, and each `--forget`, makes every other delegating session rebuild its policy once (`approvals.rs:304` to `338`). It is harmless: the closure does not read `trust.json` (its trust state is fixed at launch, `headless.rs:541` to `542`, `566`), so the rebuild gives the same policy, and the guard sees the same rules.

```rust
pub struct FolderRecord { pub rules: BTreeSet<Rule> }
pub enum Lookup {
    /// A `dirs` entry at the folder or above it. Nothing is checked (R1).
    Tree,
    /// A `folders` record for the folder, and no `dirs` entry that covers it.
    Folder { rules: BTreeSet<Rule> },
    None,
}
impl TrustStore {
    pub fn lookup(&self, folder: &Path) -> Lookup;                  // decision D12
    pub fn remember(&mut self, folder: &Path, rules: &BTreeSet<Rule>) -> Result<(), TrustError>;
    pub fn forget(&mut self, folder: &Path) -> Result<Forgotten, TrustError>;
    pub fn narrow(&mut self, folder: &Path, rules: &BTreeSet<Rule>) -> Result<(), TrustError>;
    pub fn entries(&self) -> Vec<Entry>;                            // for --list
}
```

`lookup` resolves the queried path and compares stored keys as written, as `state_for` does (`trust.rs:292` to `301`). So a link to a remembered folder is trusted, and a link swapped in later carries no trust. `remember` refuses what `trust_dir` refuses (`159` to `175`): too broad, not a directory, not UTF-8. `Forgotten` says what `forget` found in the file it read under the lock: whether a `dirs` entry or a record was removed, and the `dirs` entry above that still covers the folder, if any. `fusor trust --forget` prints its line from that value and not from the copy it loaded.

### Keys before models

A new file, `crates/fusor-code/src/launch_plan.rs`, lane A's, gains one function that both modes call where `choose_models` is called today (`launch.rs:352` to `363`):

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

`plan` makes the checks launch makes today, in a new order: any key at all; the lead (`choose_models`, `built`, `require_ref`, `provider_key`); then, when the session can delegate, the sidekick the same way. It needs the prices, so their load (`launch.rs:446` to `449`) moves up to just before it. `-p` turns every result but `Run` into exit 2. The chat asks. The checks at `launch.rs:382` to `385`, `451` to `467` and `485` to `490` stay where they are as a second line: after `plan` they cannot fail.

### One read for a check and its use

The review bot's three findings on this plan were one fault: something is checked, and then the thing is read again to be used, and the two reads can differ. The rule for every part: **what is checked, shown or accepted is the value that is then applied or written. Where a second read cannot be avoided, it is checked again on its own bytes.** Every place in this plan and the spec that checks and then reads, shows and then applies, or loads and then writes after a wait:

| Place | One read for both sides? | Part |
| --- | --- | --- |
| A folder's settings file: kind and size, then the read | Yes, after this round: one open, and the checks and the read on that handle (Task 6). Before, the plan checked by path and then opened | 1b-2 |
| The guard: the folder's rules, then the settings the policy is built from | Yes, after this round: `load_checked` and one `OnceFs` (Task 13). Before, two reads | 1b-4 |
| The launch's own settings load, which gives the mode | Yes, after this round: the same `load_checked`. Before, it was not checked | 1b-4 |
| The trust question: the rules drawn, then the rules accepted | Yes: `accept` takes the drawn rules. Until 1b-4 the interim is stated in Task 8 and under "Noted, not fixed" | 1b-4 |
| `--trust`: the rules `accept` reads, then the launch's load | Two reads. The second is checked against the first, so a rule between them stops the launch and is not applied | 1b-4 |
| A remembered folder's launch check: the rules compared, the record rewritten, the rules accepted | Yes, after this round: one `FolderRules` serves all three, and the rewrite is `narrow`, which only takes rules away (Task 19). Before, "the rules now" could be read as a second read, and `remember` could have made a forgotten record again | 1c-1, 1c-2 |
| The change question: the rules shown, then the rules its row 1 records | Yes, after this round: row 1 records the rules the question drew (Task 20). Before, the text said "the rules the folder has now" | 1c-2 |
| `fusor config report`: how the folder is trusted, then the settings it prints | Yes, after this round: `load_checked` (Task 19). Before, a lookup and then a plain load | 1c-2 |
| `trust.json`: loaded, then written after a wait or beside another writer | Yes, after this round: every write reads the file under a lock and applies one change (Task 15). Before, `dirs` and `content` started from the process's copy, and nothing kept two writers apart | 1c-1 |
| `fusor trust --forget`: what it says it removed | Yes, after this round: it prints from what `forget` read under the lock | 1c-1 |
| The launch question and the defaults question: the pairs and rates shown, then the pair run and saved | Yes: a row holds its two model references, and the answer uses that row's. The rates come from the price table the launch loaded once, which also prices the session. Nothing is worked out again after an answer (Tasks 25, 27) | 2a-2, 2b |
| The settings writer: `~/.fusor/settings.json` read, merged, written | One read, made when it writes, never the copy the launch loaded. It takes no lock: it is the only code in Fusor that writes the file, and each of its writes sets the same two keys and keeps the rest, so of two Fusor writers the later answer stands and no other key is lost. An editor saving the file in the same instant can still lose its change, as with `fusor setup` today (Task 26) | 2b |
| The key step: a typed key tested, then stored | One value: the string that was tested is the string stored. `credentials::store` (`credentials.rs:104`) reads the file when it writes and adds to it. It has no lock, as today: two key steps that finish together can lose one typed key, and the person types it again | 2a-1, 2a-2 |
| After a key is stored, the keys are read again | Two reads, on purpose: the scanner must know every key on disk. A key that another process changed in between is used untested, and its provider refuses it at the first request. Noted, not fixed | 2a-2 |
| Instruction files named in the banner, then loaded | Not in this plan: the banner's `Instructions:` line is the spec's step 4. That step must print the list the loader returned and not look at the disk again. The lead is told | none |

One smaller one stays as it is, for a stated reason: `row_one_refusal` looks at the folder's owner and mode when the question is built and not again at the answer (R3 is advice about who can write the folder, and R2 already says a path is not a fixed thing).

## What a launch prints and returns, by state

`-p` never asks. A launch with no terminal never asks and never reaches the trust check.

| State | `fusor -p PROMPT --land hold` | `fusor` with no terminal | From |
| --- | --- | --- | --- |
| Not trusted | Exit 3. Today's text until 1c-2, then `fusor: /path is not trusted, and -p never asks. Run fusor trust once, or pass --trust for this run, or --no-trust to run without the folder's files.` | Exit 2, today's text | pinned today |
| `--trust` | Runs. `fusor: trusting /path and everything below it for this run only`, as today | Exit 2 | pinned today |
| `--trust` in the home directory | Exit 3, `refusing to trust …`, as today | Exit 2 | pinned today |
| `--trust PATH` naming another folder | Exit 2: `fusor: --trust names /x, but this session runs in /y.` | Exit 2 | 1c-1 |
| `--no-trust` | Runs the lead alone on the person's own settings. `fusor.delegation` is `off: this folder's files are not loaded` | Exit 2 | 1b-3 |
| `--trust --no-trust` | Exit 2, the parser's error | Exit 2, the parser's error | 1b-3 |
| Trusted by `fusor trust`, the folder itself or a directory above | Runs, as today, in every part. Nothing is compared: a folder cloned again at the path runs, and a folder that gained an allow rule runs (R1) | Exit 2 | pinned today, and by a new pin in 1a |
| Remembered by the question, same rules or fewer | Runs. Writes nothing | Exit 2 | 1c-2 |
| Remembered by the question, a new rule | Exit 3: `fusor: the settings in /path gained rules since you trusted it, and -p never asks. Run fusor there to review them, or pass --trust for this run.` | Exit 2 | 1c-2 |
| A broken `trust.json` | Exit 3, the error and its fix, as today | Exit 2 | pinned today |
| No key at all, no lead named, or a named lead that resolves to no provider with a key | Exit 2: `fusor: no provider key found, and -p never asks. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, or run fusor setup.` | Exit 2 | 2a-1 |
| No key at all, a named or saved lead at Anthropic, OpenAI or OpenRouter | Exit 2, today's text for that provider's key: ``fusor: set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup` `` | Exit 2 | 2a-1 |
| An OpenAI key alone, nothing named | Exit 2, today's text | Exit 2 | pinned in 2a-1 |
| A named lead, keys that give no sidekick | Exit 2: `fusor: openai:gpt-6-luna leads, but the keys present give no default sidekick. Name one with --sidekick-model, or pass --no-delegate to run the lead alone.` | Exit 2 | 2a-1 |
| A model with no key, no price row, or a provider not built | Exit 2, today's text | Exit 2 | pinned in 2a-1 |
| No `--land` | Exit 2, today's text, before the trust check | n/a | pinned today |

**What `-p` changes for a script, in full.** Named here because the rule is "as today unless named":

- A trusted folder's `lead.model`, `sidekick.model`, and a `model` at another destination, are not used; and its permission mode is not used where it would loosen the person's own (1a). Each says one line on stderr.
- A folder's settings file that is not a regular file, or is over 1 MiB, is reported and applies nothing, and while there is one the run does not delegate: the lead works alone, with one line (1b-2).
- A trusted folder's `effortLevel`, `profile.level`, `autoCompactEnabled` and `autoCompactWindow` each say one line on stderr when they are the value in force (1b-2).
- With `--trust`, a rule that the folder's settings gain during the run is not applied, and new delegation stops (1b-4). A folder trusted by `fusor trust` is not affected.
- The texts of four stops change and their exit codes do not: not trusted (1c-2), no key, a named lead with no sidekick, and the delegation-off line outside a repository or in one with no commit (2a-1).
- With no key and a named or saved lead that resolves to Anthropic, OpenAI or OpenRouter, the stop is today's text for that provider's missing key, not the general no-key text (2a-1, the spec's line 30).
- On stderr only, a lead that cannot run (no key, no price row, a provider not built) is reported before a missing sidekick. Before, a named lead with keys that give no sidekick got the sidekick text first (2a-1).
- On stderr only, notes that used to precede a stop are not printed when the launch now stops earlier, over the lead's or the sidekick's key or price. There are five: the `opusplan` note, the 1M-context note, the folder-mode origin line (`permission mode … comes from … in this folder`), the `ignoring unknown permissions.defaultMode` warning and the `ignoring permission rule …` lines (2a-1).
- A price table that cannot be read can now be reported before a bad sidekick name, a missing default sidekick or a provider that is not built. Before, each of those came first. The exit code is 2 either way (2a-1).
- The `fusor: delegation off: <reason>` line is one line: a line break or tab in git's reason is shown as a space (2a-1).
- `--no-trust` and `--trust PATH` are new.
- In a Fusor home that group or others can write and that holds no `trust.json`, stderr differs and the exit code does not (1c-1). Before, every launch there stopped with exit 3 and the `… has mode 775, which others can write, so nothing is trusted` text. Now the launch goes on to the folder's own trust decision, so an untrusted folder is still exit 3, with the not-trusted text, and a `--trust` or `--no-trust` run starts. Each such launch says one line first: ``fusor: warning: other users can write /home/you/.fusor (mode 775), where your settings and keys are read from; run `chmod 700 /home/you/.fusor`.`` A home that holds a `trust.json` is refused as before, after the same line. A home with mode 0700, or one others can only read, says nothing.

## Unchanged behaviour, and the tests that pin it

A part that changes one of these files runs the tests named here before and after.

| Behaviour | Pinned by |
| --- | --- |
| `-p` in an untrusted folder: exit 3, no model called, no session | `untrusted_dir_exits_3_and_calls_no_model`, `untrusted_run_logs_nothing` (`crates/fusor-code/tests/trust_gate.rs:20`, `376`) |
| The fixture's guarantees once trusted: the folder's endpoint, key, helper, hooks and status line do nothing | `trusted_run_ignores_repo_endpoint_and_runs_no_repo_commands` (`trust_gate.rs:42`) |
| `fusor trust`, and trust judged at the project root | `persisted_trust_allows_headless_run` (`85`), `trust_is_decided_for_the_project_root_not_the_working_directory` (`142`), and every test of `crates/fusor-config/tests/trust.rs` |
| `-p` after `fusor trust`, when the folder is cloned again at its path, and when it gains an allow rule: it runs | No test today: `persisted_trust_allows_headless_run` never clones again. 1a adds `print_mode_after_fusor_trust_runs_on_a_recloned_folder_and_with_a_new_rule` as a pin, passing before any change. Every later part of lane B runs it |
| `--trust`: one run, nothing written; refused in the home directory; works with a broken file | `trust_flag_grants_one_run_without_persisting` (`110`), `trust_flag_refuses_the_home_directory` (`170`), `broken_trust_file_is_named_with_a_fix_and_trusts_nothing` (`195`) |
| `fusor config report` | `trust_gate.rs:222` to `355`, five tests |
| `-p` with no `--land`: exit 2 and its exact text | `p_without_land_flag_exits_2` (`crates/fusor-code/tests/headless.rs:33`) |
| `-p` with no key, and with an OpenAI key alone: exit 2 | `p_with_no_key_names_the_keys_that_work` (`headless.rs:1435`). It checks parts of the text only. 2a-1 adds exact pins first (Task 21) |
| `-p` with a named lead and no sidekick: exit 2, names `--sidekick-model` | `p_named_lead_without_a_sidekick_asks_for_sidekick_model` (`headless.rs:1464`) |
| `-p` with a provider not built: exit 2 | `p_model_with_unbuilt_provider_exits_2` (`headless.rs:1160`) |
| `-p` with a missing key for the chosen model, and with a lead that has no price | No test today. 2a-1 adds both pins first (Task 21) |
| `-p` outside a repository runs without delegation | `p_in_non_git_dir_runs_without_delegation` (`crates/fusor-code/tests/delegation.rs:533`), `p_outside_a_repo_needs_no_sidekick_key` (`headless.rs:1599`). 2a-1 changes the first one's stderr line and nothing else in it |
| `fusor setup` | all eleven tests of `crates/fusor-code/tests/setup.rs`, and the two in `setup.rs:381` and `409` |
| A launch with no terminal: exit 2 and its text | `no_terminal_prints_usage` (`crates/fusor-code/tests/smoke.rs`) |
| A bare `fusor` on a real terminal in an untrusted folder: exit 3 and today's text | No test today. 1b-1 adds `a_bare_fusor_in_an_untrusted_folder_exits_3_on_a_real_terminal` as a pin. 1b-2 replaces it with the question's tests |
| Every interactive launch that passes today's gates with flags | every test of `crates/fusor-tui/tests/terminal.rs`: the rig passes `--trust --no-delegate --model` |
| The policy rebuild, and what a failed one does | `crates/fusor-supervisor/tests/approvals.rs` |
| The on-demand loader | `crates/fusor-config/tests/instructions.rs` |
| A folder's permission mode on the allow list is kept by the settings loader | `repo_default_mode_that_does_not_escalate_applies`, `repo_default_mode_outside_the_allowlist_is_refused`, `repo_default_mode_on_the_allowlist_is_kept` (`crates/fusor-config/tests/settings.rs:995`, `1251`, `1284`). Task 2 does not change the loader, so all three pass unchanged |

## Part 1a: a folder never chooses where code is sent, and never loosens the mode

**Lane B. Base:** `main`. It depends on nothing.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/settings.rs` | `REPO_REFUSED_KEYS` (`105`) gains `lead.model`, `sidekick.model`, `fallbackModel`, `advisorModel`, `modelOverrides`. `is_refused_repo_env` (`1060`) refuses a name that ends `_MODEL`. `merge` (`1416`) keeps the `model` and the `permissions.defaultMode` of the highest layer that is not a folder's; `MergedSettings::own_model` and `own_default_mode` return them. `folder_model_file` and `folder_mode_file` return the file's name from `PROJECT_SETTINGS_FILES` when `/model` or `/permissions/defaultMode` came from a folder (`sources`, `548`). |
| `crates/fusor-config/tests/settings.rs` | Four new tests. The last stanza of `sidekick_model_comes_from_a_fusor_layer` (`879`) and of `lead_model_comes_from_a_fusor_layer` (`899`) changes: a folder's value is now refused before its type is checked, so the report holds a refused key and no file error. |
| `crates/fusor-code/src/headless.rs` | `choose_models` (`122`); `Models` (`67`) gains two fields. Eight unit tests. |
| `crates/fusor-code/src/launch.rs` | The named lines, in one block after the lead's two notes (`365` to `372`). `settings_mode`, a new function beside `ModeOrigin` (`59`), and its use where the mode is worked out (`402` to `413`). Three unit tests. |
| `crates/fusor-code/src/config_cmd.rs` | A refused folder `model` joins `refused_repo_keys` at `/model`, and a refused folder mode at `/permissions/defaultMode` (`128`, `154`). The mode the report builds its policy with (`35`) comes from `settings_mode`. |
| `crates/fusor-code/tests/trust_gate.rs` | One pin and four tests. |
| `CHANGELOG.md` | Two entries under `Changed`. |

### Task 1: the destination rule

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
3. It does not resolve, or resolves to a model with no price row: refused. `choose_models` takes the price check as a function, so launch and `fusor config report` give it the one table they read.
4. `Destination::of` of the two leads are equal: the folder's lead is used and `folder_model` is set.
5. Else: refused. The first lead is used and `refused_model` is set.

Launch prints, once each, on stderr, in both modes:

```
fusor: model in .claude/settings.json is not used: a folder's settings cannot choose where code is sent.
fusor: lead.model in .fusor/settings.json is not used: a folder's settings cannot choose where code is sent.
fusor: sidekick.model in .fusor/settings.json is not used: a folder's settings cannot choose where code is sent.
```

- The first is for `Models.refused_model`.
- The other two are new with ruling R1. Without them, a refused `lead.model` or `sidekick.model` moves a run to the default pairing, which can be another provider, and only the general "some config was skipped" line (`launch.rs:322` to `327`) says anything. Launch prints one for each file with an entry of `report.refused_repo_keys` whose pointer is `/lead/model` or `/sidekick/model` or lies below one of them (a value that is an object). They are printed before `choose_models` is called, so a launch that stops there has named them; on that error launch also prints the first line when a folder's `model` is set and no flag, resumed session or `lead.model` named the lead.
- The file is one of the three names Fusor holds. The value is never printed.

**A pin first,** added and passing before any change, in `crates/fusor-code/tests/trust_gate.rs`:

- `print_mode_after_fusor_trust_runs_on_a_recloned_folder_and_with_a_new_rule`: after `fusor trust`, the folder is removed and a fresh copy of the fixture is put at the same path: `-p` runs. Then an allow rule is written to its `.claude/settings.json`: `-p` runs. This is what a script that ran `fusor trust` once relies on, and no part may break it (R1).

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
- `a_repository_default_cannot_undo_the_persons_model`, in two halves, each of which fails today:
  - The person's `model` is `fable`, with an Anthropic key and an OpenAI key. A folder's `default` resolves to the default pairing's lead, Opus at Anthropic, the same destination, so it is used and `folder_model` is set.
  - The person's own `model`, in `~/.claude/settings.json`, is `openai:gpt-6-luna`. A folder's `default` resolves to Opus at Anthropic, another destination. It is refused: the lead stays `openai:gpt-6-luna` and `refused_model` names the file. Today the folder's `default` wins and the lead moves to Anthropic.
- `a_flag_or_a_saved_lead_leaves_the_folders_model_unread`: with `--model` or `lead.model`, neither new field is set.

In `crates/fusor-code/tests/trust_gate.rs`:

- `the_refusal_names_the_key_and_the_file_and_not_the_value`: the fixture's copy gains `.claude/settings.json` with `"model": "openai:gpt-6-luna-CANARY"`. `-p … --trust` exits 0. The request went to the Anthropic mock with the person's model. Stderr holds the line, with `.claude/settings.json`, and does not hold `CANARY`. No request reached the OpenAI mock.
- `a_refused_folder_lead_or_sidekick_model_is_named`: the copy's `.fusor/settings.json` sets `lead.model` and `sidekick.model` to values holding `CANARY`. Stderr holds both lines, each with the file's name, and no `CANARY`.
- `config_report_lists_a_refused_folder_model`: after `fusor trust`, `config report --json` lists `/model` under `refused_repo_keys` and reports the person's model.

### Task 2: the mode rule (R5)

**What the code does today.** A folder's `permissions.defaultMode` replaces the person's own, whatever either says:

- The folder's three files are layered above the person's two (`settings.rs:808` to `823`).
- For a scalar, the higher layer's value stands (`merge_object`, `settings.rs:1494` to `1495`).
- `permissions()` reads the merged `/permissions/defaultMode` (`557` to `565`), and launch takes it when no flag is given (`launch.rs:402` to `406`).
- `sanitise` lets a folder set `default`, `acceptEdits`, `plan` or `dontAsk` (`REPO_ALLOWED_MODES`, `settings.rs:134`).

So with `plan` in `~/.fusor/settings.json`, a trusted folder's `default` or `acceptEdits` starts the session in that looser mode, with no line said. Nothing prevents it. The existing tests do not cover it: `repo_default_mode_on_the_allowlist_is_kept` (`crates/fusor-config/tests/settings.rs:1284`) shows a folder's mode winning over the person's `bypassPermissions`, which tightens, and `repo_default_mode_that_does_not_escalate_applies` (`995`) shows a folder's `acceptEdits` applying when the person set none.

**The rule.** `settings_mode(settings: &MergedSettings) -> (Option<String>, Option<&'static str>)` in `launch.rs` gives the mode the settings name and, when a folder's mode was refused, that folder file's name:

1. The merged mode did not come from a folder (`folder_mode_file` is `None`): the merged mode, as today.
2. It came from a folder, and the person's own layers set none (`own_default_mode`): the folder's mode, as today. In the question it is shown as a rule. Where it is looser than `default` and is the mode in force, launch says `fusor: permission mode acceptEdits comes from .claude/settings.json in this folder.`, on a resume once the journal has decided the mode, and `fusor config report` shows it. Where the person's own layers set a word that is no mode, or a value that is present and is not text (a number, an object, `null`, or a `permissions` that is no object; the loader keeps its JSON text before `sanitise`), launch says `ignoring unknown permissions.defaultMode`, it counts as `default`, and a folder's looser mode is refused with the line below. A valid mode in a lower layer of the person's own still stands.
3. It came from a folder and the person's own layers set one: the folder's mode is used only when the person's is not stricter than it, by `mode_is_stricter` (`fusor-supervisor/src/approvals.rs:46` to `56`), the order launch already uses. Otherwise the person's own mode is used and the folder's file is named. `plan` and `dontAsk` are not comparable: for that pair, either way round, the person's own stands and the folder's file is named. The pair is checked in `settings_mode`; `mode_is_stricter` is not edited.

"The person's own layers" are every layer that is not a folder's: managed, `--settings`, `~/.fusor/settings.json` and `~/.claude/settings.json`. `--permission-mode` still wins over all of it, as today. Launch prints, once, on stderr, in both modes:

```
fusor: permissions.defaultMode in .claude/settings.json is not used: a folder's settings cannot loosen your permission mode.
```

So a folder's `default` can never replace the person's `plan` or `dontAsk`, and a folder's `acceptEdits` can never replace the person's `default`, `plan` or `dontAsk`. A folder can still tighten: its `plan` is used over the person's `acceptEdits`, but not over the person's `dontAsk`. The settings loader does not change, and neither does `sanitise`.

**Failing tests first.**

- `own_default_mode_leaves_the_folder_out` (`crates/fusor-config/tests/settings.rs`): the person's file says `plan` and a folder's says `default`. `own_default_mode` is `plan`, `folder_mode_file` names the folder's file, and `permissions().default_mode` is still `default`, as today.
- In `launch.rs`'s test module, beside the mode tests there (`2087` to `2157`):
  - `a_folder_default_cannot_replace_the_persons_plan`: `settings_mode` gives `plan` and names the file. The same for a folder's `acceptEdits` against the person's `default`, and a folder's `dontAsk` against the person's `plan`.
  - `a_folder_mode_stricter_than_the_persons_is_used`: a folder's `plan` over the person's `acceptEdits`, and over the person's `bypassPermissions`.
  - `a_folder_mode_applies_when_the_person_set_none`: `acceptEdits` from a folder, nothing from the person: used, and no file is named.
- `a_folder_mode_cannot_loosen_the_persons_mode` (`crates/fusor-code/tests/trust_gate.rs`): the home's `~/.fusor/settings.json` says `plan`, the fixture's copy says `acceptEdits`, and the scripted reply calls `Edit`. With `--trust` the logged decision is not `allow`, the file is unchanged, and stderr holds the line. With the person's file removed, the same run allows the edit, and stderr holds the line that says the mode comes from the folder: the folder's mode is real and is said.

### Verifying 1a

```
cargo test --locked -p fusor-config --test settings
cargo test --locked -p fusor-code --bin fusor choose_models
cargo test --locked -p fusor-code --bin fusor a_repository
cargo test --locked -p fusor-code --bin fusor a_folder
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-code --test headless
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

Integrator only: `cargo test --locked --workspace`; the commit, the push and the pull request.

### Out of scope for 1a

The question. `--fusion`, `fusions` and `/model save` (live-pairing step 4). Any change to what the person's own files may set. Any change to what a mode means.

### How the reviewer checks 1a

- `lead.model` and `sidekick.model` are in `REPO_REFUSED_KEYS`, so all three folder files lose them.
- A hostile folder cannot pick a provider or an OpenRouter vendor: run the `trust_gate` test, then change its value to each row of the spec's table of values by hand.
- No refusal line holds a byte of the value.
- `-p` and the chat share both rules: the model rule is in `choose_models`, and nothing else reads `settings.model()` for a lead (`grep -rn '\.model()' crates/fusor-code/src`); the mode rule is in `settings_mode`, and nothing else reads `default_mode` (`grep -rn 'default_mode' crates/fusor-code/src`).
- The two changed tests in `fusor-config` lost only their last stanza.
- The pin passes before the first change and after the last.

## Part 1b-1: the list reader and the pre-chat seam

**Lane B. Base:** `main`. It depends on nothing, and shares no line with 1a, so it is opened while 1a is in review.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/ask.rs` (new) | `shown_safely`, `shown_rule`, `Question`, `Row`, `Answer`, `Asking`, `Step`, `ask`. |
| `crates/fusor-tui/src/ask/tests.rs` (new) | 44 tests. |
| `crates/fusor-tui/src/lib.rs` | `pub mod ask;` and the exports. |
| `crates/fusor-code/src/prechat.rs` (new) | `Prechat`, `Asker`. |
| `crates/fusor-code/src/main.rs` | `mod prechat;`. |
| `crates/fusor-code/Cargo.toml` | The `termios` feature on the `rustix` line. |
| `crates/fusor-code/src/launch.rs` | `prepare`, `prepare_resumed`, `prepare_in` and `prepare_resuming` take `Option<Asker<'_>>` (`187` to `229`); `hand_over` on the line after `cancel_on_signals` (`523`). |
| `crates/fusor-code/src/tui_cmd.rs` | `run` (`40`) makes the `Prechat`; `chat` passes the `Asker` (`213` to `216`); the loop in `run` calls `take_back` when another launch follows. |
| `crates/fusor-code/src/headless.rs` | `run` passes `None` (`487`). |
| `crates/fusor-tui/tests/terminal.rs` | `Rig::bare`; two lines that name the files below as modules. |
| `crates/fusor-tui/tests/terminal/trust.rs` (new) | Five tests. Lane B's terminal tests go here. |
| `crates/fusor-tui/tests/terminal/models.rs` (new) | A comment only. Lane A's terminal tests go here. |

### Task 3: the text made safe, and the rules for keys

Build `shown_safely`, `shown_rule` and `Asking` as "The design the parts share" gives them. `Asking` takes the pause and the burst time as fields, set from `approvals::PAUSE` and 50 milliseconds.

**Failing tests first,** in `ask/tests.rs`. Each makes its own instants from one `Instant::now()` plus a duration.

- `control_characters_escape_sequences_and_direction_marks_become_question_marks`: a string with a newline, a tab, `\x1b[31m`, U+009B, U+202E and U+2066 has one `?` for each and no other change.
- `invisible_characters_become_question_marks`: every character of the set above gives `?`, from both functions; the neighbours of the ranges are unchanged.
- `a_rule_with_an_invisible_character_draws_differently`: `Bash(git status)`, and the same with U+200B inside.
- `a_rule_is_cut_at_80_characters_and_a_path_is_never_cut`: the cut rule ends with `… (+3 more)`.
- `a_cut_rule_never_looks_whole`: a whole rule of 80 characters, and two rules that differ from it only after character 80: neither draws as the whole rule, and their `+N` differ as their lengths do.
- `a_rule_shows_at_most_one_combining_mark_per_character`: a second and a third accent become `?`; 100 accents are counted in `+N`; a path keeps its marks.
- `a_folder_with_no_rules_starts_with_a_row_marked`: `marked: Some(0)`; the first line starts with `❯`.
- `no_row_is_marked_when_none_is_given`: no line starts with `❯`.
- `enter_with_no_row_marked_does_nothing`: Enter, alone, after the pause, then a tick: `Wait`.
- `a_digit_moves_the_mark_and_chooses_nothing`: `2`, a tick: the mark is on the second row and the step is `Redraw`. Then Enter and a tick: `Done(Row(1))`.
- `up_and_down_move_the_mark_and_stop_at_the_ends`.
- `from_no_mark_down_goes_to_the_first_row_and_up_to_the_last`.
- `a_letter_does_nothing`: `y`, `a`, `n`, `q`, each alone, each followed by a tick.
- `a_key_in_the_first_second_answers_nothing`: Enter at 999 milliseconds with a row marked, then ticks to 3 seconds: `Wait`. Enter at 1,001 milliseconds and a tick 60 milliseconds later: `Done`.
- `a_held_enter_answers_nothing_however_long_it_is_held`: Enter every 90 milliseconds from 0 for three seconds: `Wait` at every tick.
- `a_line_typed_across_the_draw_answers_nothing`: a key every 150 milliseconds from 0, ending in Enter after the first second: `Wait`.
- `a_repeated_key_answers_nothing_and_restarts_the_pause`: an Enter of kind `Repeat` after the pause: `Wait`, and a press 999 milliseconds after it is `Wait` too.
- `one_press_after_a_quiet_second_still_answers`.
- `a_paste_answers_nothing`: `Event::Paste("1\r")`: `Wait`.
- `a_paste_voids_a_key_held_before_it`.
- `a_paste_starts_a_fresh_quiet_second`: a paste at 300 milliseconds and Enter at 1,050: `Wait`. A paste at 5 seconds and Enter 500 milliseconds later: `Wait`. Enter a full second after the paste: `Done`.
- `a_burst_of_keys_answers_nothing`: `2` and Enter 10 milliseconds apart, then a tick a second later: `Wait`, and the mark has not moved.
- `the_first_key_of_a_burst_is_void_too`: Enter, then `x` 49 milliseconds later: no `Done` on any later tick.
- `two_keys_50_milliseconds_apart_both_count`.
- `a_held_key_is_not_applied_before_50_milliseconds`.
- `a_key_release_does_nothing`.
- `a_press_and_its_release_40_milliseconds_later_answers`: a press at 1,100 milliseconds and its release at 1,140: `Done`.
- `ctrl_c_quits_inside_the_pause_and_inside_a_burst`: `Done(Interrupt)` at 10 milliseconds; and again as the second key of a burst.
- `esc_is_its_own_answer`.
- `the_mark_cannot_rest_on_a_row_that_is_not_offered`: a first row with `not_offered`: Down from no mark goes to the second; `1` does nothing; Up from the second stays.
- `a_row_that_is_not_offered_shows_its_reason`: the reason is on its own line under the label, at the label's column, and both lines are dim.
- `a_detail_line_is_drawn_under_its_row`.
- `a_window_too_short_takes_no_answer_but_esc_and_ctrl_c`: `lines(false)` says `Make the window taller to answer.`; Enter with a row marked is `Wait`.
- `a_resize_redraws`.
- `rows_first_shown_by_a_resize_get_their_own_pause`: `lines(false)`, then `lines(true)`: a key within a second of that draw is `Wait`, and a key held from before is dropped.
- `a_row_with_a_long_reason_is_answerable_at_80_columns_and_24_rows`: a reason of 126 columns: `fits(80, 24)` is true, every word is drawn, no line is wider than 80, and Enter is `Done`.
- `a_wrapped_question_in_too_few_rows_says_taller_and_takes_no_answer`: the same question at 80 columns and 6 rows.
- `a_long_label_a_detail_and_a_footer_wrap_too`.
- `a_word_longer_than_the_window_is_broken_and_nothing_is_lost`.
- `wide_characters_wrap_by_display_width`.
- `a_window_under_40_columns_says_wider`: `Make the window wider to answer.`, and Enter is `Wait`.
- `the_footer_says_when_keys_wait`: the footer's line in both states, and when a redraw is due.
- `the_drain_waits_a_bounded_time_for_the_last_reader`.
- `dropping_the_question_gives_the_terminal_back`: the guard, with no terminal.

### Task 4: the function that asks

Build `ask` as its eight steps say, the drain before the viewport. It has no unit test: it owns a real terminal. 1b-2 tests it on a pty. In this part it has no caller, and it is public, so no lint complains.

### Task 5: the seam

Build "The pre-chat seam": `Prechat`, `Asker`, the four signatures, `hand_over` and `take_back`. `Prechat::ask` and `Prechat::cooked` have no caller in this part and take the `dead_code` allowance ("Standing rules").

**The rig.** `Rig::launch` keeps its flags for every existing test. A new `Rig::bare(home, cwd, args, env, first)` starts `fusor` in `cwd` with only `args`, and waits for `first`. Bare tests set `ANTHROPIC_API_KEY=sk-ant-test-key` beside `FUSOR_FAKE_PROVIDER`, so the models resolve and no client is built (`launch.rs:476` to `484`). The rig's project is a fresh `git init` with no commit (`terminal.rs:1976` to `1999`). `terminal.rs` gains `#[path = "terminal/trust.rs"] mod trust;` and the same for `models`. A file in a directory under `tests/` is not a test target of its own, and a module can use the rig's private items, so each lane adds tests to its own file and neither edits the other's.

**Failing test first,** then two pins:

- `an_interrupt_before_the_chat_restores_the_terminal_and_exits_130` (`terminal/trust.rs`): `Rig::bare` with `--trust` and a rig-only variable, `FUSOR_RIG_HOLD_BEFORE_CHAT_MS`, that makes `prepare_resuming` wait just before `cancel_on_signals` and `hand_over`. The test writes byte 3 while the terminal is in cooked mode, which the terminal turns into SIGINT. Exit 130, and the terminal is restored (`assert_restored`). The variable is read only under the `test-rig` feature and debug assertions.
- `a_bare_fusor_in_an_untrusted_folder_exits_3_on_a_real_terminal` (`terminal/trust.rs`): `Rig::bare` with no flag: exit 3 and today's text. It passes before and after this part. 1b-2 replaces it.
- `one_interrupt_after_the_last_chat_ends_leaves_its_exit_alone` (`terminal/trust.rs`): a second rig-only variable, `FUSOR_RIG_HOLD_AFTER_CHAT_MS`, makes `chat` wait just after `fusor_tui::run` returns. The test quits the chat, writes byte 3 during the wait, and the exit is 0, as it was before this part. It fails if the listener is taken back when the chat ends.
- `an_interrupt_before_the_next_chat_exits_130` (`terminal/trust.rs`): `/clear`, then byte 3 while the second launch waits before its chat: exit 130.
- `one_interrupt_after_the_resume_picker_is_cancelled_leaves_the_exit_alone` (`terminal/trust.rs`): a third rig-only variable, `FUSOR_RIG_HOLD_AT_EXIT_MS`, makes `run` wait after its loop. `/resume`, the picker ends with no session chosen, byte 3 during the wait: exit 0.
- Every existing test of `terminal.rs` passes unchanged.

### Verifying 1b-1

```
cargo test --locked -p fusor-tui --lib ask
cargo test --locked -p fusor-code --test headless
cargo test --locked -p fusor-code --test smoke
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
```

The last command needs a pty. A builder whose sandbox cannot open one says so, and the integrator runs it. Integrator only: `cargo test --locked --workspace`.

### Out of scope for 1b-1

Any question's words. Any use of the `Asker` but `hand_over`. Any field on `Prechat` but `signals`.

### How the reviewer checks 1b-1

- No unit test sleeps, and none opens a terminal.
- In `Asking`, Ctrl+C is tested before the pause and the burst rule.
- A key is applied in one place, `on_tick`, and never in `on_event`.
- `ask` drains before it makes the viewport, calls `input.events()` only after the first draw, and calls `leave` after its inner block, on every path.
- The rig variables are read only under `cfg(all(feature = "test-rig", debug_assertions))`.
- `-p` is untouched but for one `None`: `headless.rs` tests pass unedited.
- Between `Prechat::new` and `hand_over` no session exists: read `prepare_resuming` from its top to line `523`.

## Part 1b-2: the trust question, in its simplest safe form

**Lane B. Base:** `main` after 1a and 1b-1. This is the first pull request a person notices.

**What it is, and what it is not.** A bare `fusor` in an untrusted folder asks, when the folder's settings carry no allow rule and no mode. It offers this session or Quit. It remembers nothing, it has no "No" row (that session is 1b-3), and it does not ask at all in a folder whose settings carry an allow rule or a mode (the rules are not yet shown, and no guard yet holds them; both are 1b-4). The remembered row is not offered here. With what exists by this part it could only write a `dirs` entry, which covers the whole tree and is never checked for new rules, and that is not what the row says.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/accepted.rs` (new) | `Rule`, `FolderRules` with `counted` and `shown`, `folder_rules`; `folder_settings_not_plain` (fix round). |
| `crates/fusor-config/src/settings.rs` | `read_object` (`865`) takes the scope and reads a folder's file through `read_bounded`; `sanitise` (`897`) becomes `pub(crate)`. |
| `crates/fusor-config/src/fs.rs` | `ReadFs::read_bounded`, with a default; `StdFs` overrides it with one non-blocking open and checks on the handle. 3 tests in its module. |
| `crates/fusor-config/Cargo.toml` | `libc.workspace = true`. |
| `crates/fusor-config/src/lib.rs` | The exports. |
| `crates/fusor-config/tests/accepted.rs` (new) | 9 tests. |
| `crates/fusor-code/src/first_run.rs` (new) | `Folder`, `Trusted`, `How`, `unattended`, `attended`, `trust_question`, `after`; `can_ask` and `check_files` (fix round). 13 tests. |
| `crates/fusor-tui/src/ask.rs` (fix round) | The text is drawn and counted by the reader; any resize clears and redraws; `Asking::wanted`. 4 tests. |
| `crates/fusor-code/src/config_cmd.rs` (fix round) | `fusor config report` lists the folder's cost settings. |
| `crates/fusor-code/src/main.rs` | `mod first_run;`. |
| `crates/fusor-code/src/prechat.rs` | The field `folder`. |
| `crates/fusor-code/src/launch.rs` | The trust block (`268` to `281`) takes the decision; the instruction view (`320`) and the on-demand loader (`719` to `720`) read it; `Launch` gains `first_run` as its last field. |
| `crates/fusor-code/src/tui_cmd.rs` | `run` calls `attended` before its loop; the `TuiLaunch` literal (`238`) gains `first_run` at its end. |
| `crates/fusor-code/src/trust_cmd.rs` | Its lines show the path safely (`31` to `35`, `48`, `67` to `70`). |
| `crates/fusor-tui/src/lib.rs` | `FirstRun`; `TuiLaunch.first_run`; the notes at `Chat::start`. |
| `crates/fusor-tui/src/commands.rs` | `status` (`460`) prints the trust line after `mode:`. |
| Tests | `crates/fusor-tui/tests/terminal/trust.rs` (9); `crates/fusor-tui/src/{tests.rs,panel/tests.rs,commands/tests.rs}`; `crates/fusor-code/tests/{smoke,trust_gate}.rs`. |
| `README.md`, `SECURITY.md`, `CHANGELOG.md` | The question as it is in this part; `README.md:69` and `SECURITY.md:40` to `41`. A `Changed` entry for the bounded read. |

### Task 6: the folder's rules, read safely

Build `Rule`, `FolderRules` and `folder_rules` as "The folder's rules and the accepted rules" gives them. `new_rules` and `removed_rules` wait for 1b-4. (1b-2 built `counted(local: bool)`; 1b-4 made it `counted()`, the spec's line 38.)

`ReadFs` (`fs.rs:15`) gains:

```rust
/// Reads `p` only if what it opens, links followed, is a regular file of at most `cap` bytes.
fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> { /* `read`, then the length */ }
```

`StdFs` overrides it. **The file is opened once, and everything after is done on that open handle.** A check of the path before the open would prove nothing about what the open then gets: a writer can swap the file, or point its link at a FIFO, between the two, and the open would block the launch before the trust question. So, in order:

1. The refusal of stored login credentials that `read` makes (`fs.rs:55` to `73`).
2. One open, for reading, with `O_NONBLOCK | O_NOCTTY | O_CLOEXEC`, through `custom_flags`, as `fusor-git/src/capture.rs:1105` does. An open like this returns at once on a FIFO, and never makes a terminal device the process's own. Nothing about the path is checked first: no `std::fs::metadata`, no `exists`.
3. `File::metadata` on that handle. Not a regular file is an error, `not a regular file`. A length over the cap is an error, `larger than 1 MiB`. Both are a `NotBounded` value inside the `io::Error`, so a caller can tell them from a file that could not be opened, and the second names the cap it was given (`larger than 10 bytes` for a cap of 10).
4. The read, through the same handle, of at most `cap` bytes and one more. If the extra byte comes, the file grew after step 3, and the error is `larger than 1 MiB`.

The handle is closed on every path. `crates/fusor-config/Cargo.toml` gains `libc.workspace = true` for the three flags. `libc` is a workspace dependency already and is in the lock file, so `Cargo.lock` gains one line, in `fusor-config`'s own list. If it gains more, stop and tell the lead. The other implementations keep the default: `RecordingFs` (`fs.rs:123`), and `BaseTreeFs` (`fusor-supervisor/src/base_fs.rs:79`), which reads a commit's tree and cannot meet a FIFO.

`read_object` calls `read_bounded` with 1 MiB when the scope is a folder's (`Scope::is_repo`, `settings.rs:46`), and `read` otherwise. So a trusted load and the question read a folder's file the same way.

**Failing tests first,** in `crates/fusor-config/tests/accepted.rs`:

- `the_rules_are_the_allow_entries_and_the_mode`: one of each across the three files. `shown` is in the spec's order: Bash allow rules, other allow rules, the mode, each with its file's name.
- `default_is_no_rule_and_a_refused_mode_is_no_rule`: `default` and `bypassPermissions` give no rule.
- `a_folders_env_is_no_rule`: a file with `env` entries alone gives no rule.
- `a_file_that_does_not_parse_carries_nothing`.
- `the_local_file_counts_like_the_other_two` (as 1b-4 left it; 1b-2 built it as `the_local_file_counts_only_when_asked`).
- `a_rule_in_two_files_is_one_rule`.
- `a_settings_file_that_is_a_fifo_or_a_device_is_not_read`: `.claude/settings.json` is a FIFO, and then a link to `/dev/zero`. Each call returns at once, the report holds a file error, and no rule is counted. The same two files given to `load_settings` with `TrustState::Trusted` give the same error and apply nothing.
- `a_settings_file_over_the_limit_is_not_read`: 1 MiB and one byte.

In `fs.rs`'s own test module, since they need a private seam. `StdFs::read_bounded` is a thin call of a private function that takes two hooks, one run just before the open and one just after the check of the handle. Production passes two that do nothing. Each test runs the read on a thread and fails if no answer comes in 5 seconds, so a read that blocks is a failure and not a hung run:

- `a_settings_file_swapped_for_a_fifo_before_the_open_cannot_block`: the path is a regular file. The first hook replaces it with a FIFO. The read returns at once with `not a regular file`. Then the same with a link to a regular file that the hook points at a FIFO.
- `a_settings_file_that_grows_after_the_check_is_still_refused`: the file is at the cap. The second hook adds one byte. The error is `larger than 1 MiB`, and no byte of the file is returned.
- `a_bounded_read_judges_what_it_opened_and_not_what_was_there_before`: the path is a FIFO. The first hook replaces it with a regular file under the cap. The bytes come back. A read that checks the path before it opens says `not a regular file` here, so this test fails if a path check is put back.
- `the_rules_shown_are_the_rules_trust_applies`: over a tree with all three files, a refused mode, a file that does not parse and a file over the limit, the allow rules that `load_settings(Trusted)` gives from the folder's layers equal the allow rules of `folder_rules(..).counted()`.

Every existing test of `crates/fusor-config/tests/settings.rs` passes unchanged.

**Added in the fix round.** `folder_settings_not_plain(paths, fs)` gives the first of the three files that exists and is not a regular file within the cap, with why, through the same bounded open. A file that cannot be opened at all is not one: a plain read of it fails at once. `launch.rs` calls it before it lets a launch delegate (Task 8). Tests: `a_folder_settings_file_that_is_not_a_regular_file_within_the_cap_is_named` (`tests/accepted.rs`) and `the_error_of_a_bounded_read_names_its_own_cap` (`fs.rs`).

### Task 7: the question and its answers, as functions

```rust
/// The first question for `folder`. Reads nothing.
pub(crate) fn trust_question(folder: &Path, cwd: &Path) -> Question;
/// What a row of it means.
pub(crate) fn after(row: Answer) -> TrustAnswer;   // Session, Quit
```

**The text in this part.** The first four lines and the footer are the spec's. The paragraph stops before the spec's last sentence, `If that changes, Fusor asks before using them.`, which is not true until 1b-4.

```
Do you trust the files in this folder?

  /Users/you/src/app

Fusor will load this folder's instruction files, including ones added later,
and the model reads them as your own instructions. Its settings approve no
command and set no permission mode today.

❯ 1. Yes, for this session only
  2. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 2 move.
```

- The path is the canonical folder, through `shown_safely`. When the working directory is below it, the next line is `You are in src/app/web; trust is decided for the whole project.`, the relative path shown safely.
- The mark starts on the first row.
- All of it is `Question.text`, which the reader draws and counts (D2): at 80 columns the question is 12 lines, 13 with the `You are in` line, and a window that cannot show every one of them takes no answer.

**What the answers leave,** copied from the spec:

| Answer | Line | Result |
| --- | --- | --- |
| This session | `Trusted /Users/you/src/app for this session.` | `Folder::With`: `TrustView::run_grant_only`, `how: Session`, `tree: false` |
| Quit, Esc, Ctrl+C | `Not started: /Users/you/src/app is not trusted.` | exit 3 |

**Failing tests first,** in `first_run.rs`'s module:

- `a_folder_with_no_rules_gets_the_question_with_a_row_marked`: the whole text, line for line.
- `a_folder_path_with_escape_sequences_and_direction_marks_is_shown_safely`: a directory whose name holds `\x1b[31m` and U+202E. No line of the question, and neither answer's line, holds an escape or the mark.
- `a_launch_below_the_folder_says_where_you_are`.
- `the_question_names_nothing_else_from_the_folder`: the folder also holds `CLAUDE.md`, a `model`, an `env` entry and a git branch named `CANARY-BRANCH`. No line holds their text.
- `each_row_means_what_it_says`: `after` for each row, for Esc and for Ctrl+C.
- `session_trust_covers_one_folder`: the result's `tree` is false.

### Task 8: the question at launch, on a real terminal

`unattended` in this part is today's `trust_cmd::for_run` and the check after it (`launch.rs:270` to `279`), moved: `--trust` gives `Folder::With`, `how: Session`, `tree: true`; stored trust gives `how: Remembered`, `tree: true`; an untrusted root is exit 3 with today's text. `-p` does not change.

`attended`:

0. Before `attended`, `tui_cmd::run` calls `launch::flag_mode`: a `--permission-mode` that names no mode is exit 2 with today's text and no question, as before this part. With `--resume` and no id it also calls `picker_usage`: a `--model` that names no provider, and a price table that cannot be read, are exit 2 before the question, as they were before the trust check.
1. `--trust`: as `unattended`.
2. The folder is too broad (the home directory, `/`, a directory above home): exit 3 with one line, until 1b-3 gives it a session:

```
fusor: Fusor never trusts /Users/you itself, since that would cover everything below it. Start it in a project folder.
```

   It names no flag, because `--trust` and `-p` are both exit 3 there today. When the launch is below that folder (a home that holds `.git`), the line says so first: `fusor: /Users/you/notes is part of the project at /Users/you, the nearest folder above it that holds .git, and Fusor never trusts /Users/you itself, since that would cover everything below it. Start it in a folder with a .git of its own.`
3. The stored trust says trusted: `With`, `Remembered`, `tree: true`. A broken `trust.json` is exit 3 with its fix, as today, until 1c-2.
3a. `TERM` is unset, empty or `dumb`: no question, since it could not be drawn. Exit 3 with today's not-trusted line alone (the spec's line 34).
4. Else read `folder_rules(paths, fs)`. Nothing has been loaded from the folder: `load_settings` has not been called and no git command has run.
4a. A file was not read at all (`FolderRules.unread`: no permission, over 1 MiB, not a regular file, invalid JSON, no object at the top): no question. Exit 3 with today's text and one more line for each such file (the spec's line 33):

```
fusor: .claude/settings.json in this folder could not be read (not a regular file), so Fusor does not ask about this folder here. Fix or remove that file; --trust starts without that file's settings for one run.
```

   An entry that `sanitise` skipped in a file that was read is not this: that file is judged by step 5. Step 5 always runs too, so a folder with an unread file and a rule in another file gets both lines (`first_run::refusal_lines`).

5. `shown()` is not empty: no question. Exit 3 with today's text and one more line:

```
fusor: /Users/you/src/app is not trusted, so Fusor will not load its config or run in it. Run `fusor trust /Users/you/src/app` to trust it, or pass --trust to trust it for this run only.
fusor: its settings approve commands or set a permission mode, so Fusor does not ask about it here yet. Read its settings files first; --trust uses them for one run.
```

6. Else build the question and ask through `Prechat::ask`.

`tui_cmd::run` calls `attended` after the `Prechat` is made and before the loop, and keeps the result in `Prechat.folder`. `/clear` and `/resume` go round the loop and do not ask again. The lines a question leaves go to stderr and into `FirstRun.notes` (D7). `/status` says `trust: this session` or `trust: remembered`.

**A settings file that is not a regular file turns delegation off** (fix round, the spec's line 32). `fusor-policy`'s `hash_policy_files` reads the three files with a plain read, and only a supervisor calls it (`Supervisor::start`, `ensure_policy`). So in `prepare_resuming`, where a launch could delegate, `folder_settings_not_plain` is asked first. If it names a file, `may_delegate` is false, no sidekick is chosen and no supervisor starts; the launch prints `fusor: .claude/settings.json in this folder is not a regular file, so the lead works alone (no sidekick). Make it an ordinary file of at most 1 MiB, or remove it, to turn delegation on.`, and `/status` and the `-p` JSON say `off: .claude/settings.json is not a regular file`. The lead-alone path never reaches the hash. Not closed: a file swapped for a pipe while a delegating session runs.

**A folder's settings that change the cost are said** (fix round, the spec's line 31). `launch::folder_cost_settings` gives `model` (from `Models::folder_model`, so only where the folder's leads), `effortLevel`, `profile.level`, `autoCompactEnabled` and `autoCompactWindow` where a folder's file supplied the value in force. Part 1a's `permission mode … comes from …` line joins the same first notes, once, at a first launch and on a resume. A folder's `autoCompactEnabled` or `autoCompactWindow` of the wrong type is dropped and reported (`settings::check_folder_compaction`); the person's own files are not checked, since that would change what a mistyped value of theirs does today. Each prints `fusor: effortLevel high comes from .claude/settings.json in this folder.`, at a first launch and on a resume, and is added to `FirstRun.notes`. `fusor config report` prints `effortLevel: high, from .claude/settings.json in this folder` and lists them as `folder_cost_settings` with `--json`.

**Between the answer and the load.** The folder's settings are read once to decide whether to ask, and again by `load_settings` after the answer. A rule that lands between the two is applied, as it would be with `--trust` today. 1b-4 closes this: from then on the rules accepted are the rules the question drew.

**Failing tests first,** in `first_run.rs`'s module:

- `a_folder_with_an_allow_rule_or_a_mode_is_not_asked_and_gets_the_added_line`: `attended`'s decision, as a function of the rules read, for an allow rule, for a mode, and for neither.
- `a_folders_env_alone_does_not_stop_the_question`.
- `the_home_directory_the_root_and_above_home_get_one_line_and_exit_3`.

In `crates/fusor-tui/tests/terminal/trust.rs`, through `Rig::bare`. Each waits on the screen, never on a fixed time, and each test of an answer that counts sets `FUSOR_RIG_ASK_PAUSE_MS=0`:

- `a_bare_fusor_in_a_fresh_repository_asks_then_opens_the_chat_on_a_real_terminal`: the question is seen. Enter. `Trusted … for this session.` is in the output and the chat reaches `ready (`. `/status` says `trust: this session`.
- `keys_typed_before_the_question_answer_nothing`: through `Rig::shell` with `sleep 1` and the pause at 0, Down written at once, in a question with no row marked. Once the footer is on screen the test asserts that no row carries the mark: the waiting Down moved nothing, so the drain threw it away. A typed-ahead Enter is not used, because it arrives as Ctrl+J and answers nothing with or without the drain. Ctrl+C: exit 3.
- `a_key_in_the_first_second_answers_nothing`: `FUSOR_RIG_ASK_PAUSE_MS=30000`. Enter, then Ctrl+C. Exit 3 with the `Not started:` line, and the output never holds `Trusted`.
- `a_burst_of_keys_answers_nothing`: the pause at 0, `FUSOR_RIG_ASK_BURST_MS=30000`. `2` then Enter, then Ctrl+C. Exit 3, and the mark never moved.
- `a_paste_answers_nothing`: the pause at 0. A bracketed paste of `1\r`, then Ctrl+C. Exit 3, and the output never holds `Trusted`.
- `quit_exits_3_and_calls_no_model`: the last row. Exit 3, the `Not started:` line, no session directory, the terminal restored (`assert_restored`).
- `session_trust_writes_no_trust_file`: after "this session" and `/exit`, `~/.fusor/trust.json` does not exist.
- `clear_does_not_ask_again`: after the chat opens, `/clear`. The second chat reaches `ready (` and the output holds the question once.
- `a_folder_with_an_allow_rule_is_refused_and_told_of_trust_on_a_real_terminal`: the project's `.claude/settings.json` holds `Bash(touch *)`. No question is drawn, the output holds both lines, exit 3.

1b-1's pin `a_bare_fusor_in_an_untrusted_folder_exits_3_on_a_real_terminal` is removed: the first test above replaces it.

Added in the fix round, in the same file: `narrowing_the_window_keeps_the_question_and_the_path_on_screen` (100 to 80 columns), `narrowing_then_widening_the_window_leaves_one_copy_of_the_question` (80, 70, 80), `a_question_started_in_a_tiny_window_is_answered_only_once_it_is_whole` (30 by 5, then 80 by 24), `a_hostile_folder_name_reaches_the_terminal_only_as_question_marks`, `a_pipe_as_a_folder_settings_file_opens_the_chat_with_the_lead_alone` (`--trust`), `a_pipe_as_a_folder_settings_file_is_refused_and_named_without_a_question`, `a_usage_error_exits_2_before_the_trust_question` and `a_dumb_terminal_is_never_asked_and_exits_3`. `clear_does_not_ask_again` counts a word of the first row, since the reader now draws the question a cell at a time. In `first_run.rs`: `below_a_home_that_holds_git_the_line_says_whose_project_this_is`, `a_terminal_that_cannot_draw_the_question_is_never_asked`, `a_settings_file_that_could_not_be_read_whole_is_not_asked_about_and_is_named`. In `fusor-tui/src/ask/tests.rs`: four tests of the text's height, `fits`, wrapping and the wrapped floor. In `fusor-code/tests/delegation.rs`: `a_pipe_as_a_folder_settings_file_turns_delegation_off_and_nothing_hangs`. In `fusor-code/tests/trust_gate.rs` and `launch.rs`: three tests of the cost lines.

In `crates/fusor-code/tests/smoke.rs`:

- `no_terminal_never_asks`: an untrusted folder, stdin a pipe holding `1\n`. Exit 2, today's text, no question text in the output, no `trust.json`.

In `crates/fusor-tui/src/commands/tests.rs`, at the end of the file: `status_says_how_the_folder_is_trusted`. In `crates/fusor-tui/src/tests.rs`: `the_launchs_notes_open_the_chat`.

### Verifying 1b-2

```
cargo test --locked -p fusor-config
cargo test --locked -p fusor-code --bin fusor first_run
cargo test --locked -p fusor-code --test smoke
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-tui --lib
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
```

The last command needs a pty. A builder whose sandbox cannot open one says so, and the integrator runs it. The tests that need a terminal multiplexer skip themselves when none is installed. Integrator only: `cargo test --locked --workspace`.

### Out of scope for 1b-2

The "No" row and `--no-trust`. The rules shown. The guard. The remembered row and `trust.json`. The `-p` text. The no-terminal text.

### How the reviewer checks 1b-2

- **Nothing from the folder is printed but its path and the `You are in` line,** each through `shown_safely`.
- **No git command and no settings load before the answer.** In `attended`, `folder_rules` is the only read of the folder before `Prechat::ask`. It applies nothing.
- **A folder's settings file is opened once.** In `StdFs::read_bounded` there is one open, with `O_NONBLOCK`; `metadata` is called on the handle and never on the path; the read goes through the same handle. `grep -n 'metadata\|exists' crates/fusor-config/src/fs.rs` shows no path check on the way to that open.
- **A folder cannot answer.** `ask` reads the terminal only; `tui_cmd::run` exits before it with no terminal; `-p` never calls `attended`.
- **A folder with an allow rule or a mode is never asked about in this part,** and the text of the question promises nothing about later changes.
- **A hostile folder's settings cannot pick a model, a provider or a looser mode:** 1a's `trust_gate` tests still pass.
- `-p` is as today: `trust_gate.rs`'s existing tests, and 1a's pin, pass unedited.
- The nine rig tests, and the eight the fix round added, were run, and by whom.
- **A resize redraws the whole question.** In `ask.rs`'s `draw`, any change of size clears the window and makes the viewport again; `fits` counts the text.
- **No launch that could delegate reaches `hash_policy_files` with a pipe in place:** `folder_settings_not_plain` is asked before `may_delegate` is set.

## Part 1b-3: the session without the folder's files

**Lane B. Base:** `main` after 1b-2, and after 2a-1, which shares two places in `launch.rs` with this part ("Where the lanes meet").

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` | `Folder::Without`; `--no-trust` in `unattended` and `attended`; the "No" row; the home rule. 6 tests. |
| `crates/fusor-code/src/headless.rs` | `RunArgs` (`344`) gains `--no-trust`, with `conflicts_with = "trust"`. |
| `crates/fusor-code/src/launch.rs` | `prepare_resuming` honours `Folder::Without` (the table in "The trust decision"); `resumable` (`921`) checks the kind; the `--land` check (`238` to `253`). |
| `crates/fusor-code/src/tui_cmd.rs` | `find` passes the kind to `choices`. |
| `crates/fusor-protocol/src/journal.rs` | `JournalEntry::FolderFiles { loaded: bool }`. |
| `crates/fusor-supervisor/src/reconcile.rs` | `has_supervisor_records` (`47`) leaves `FolderFiles` out too. |
| `crates/fusor-supervisor/src/redact.rs` | `journal_entry` (`14`) passes `FolderFiles` through unchanged. |
| `crates/fusor-config/src/instructions.rs` | `OnDemand::new` (`142`) takes `nested_repositories: bool`; `load` (`253` to `267`) stops at a directory below the root that holds `.git` when it is false. |
| `crates/fusor-supervisor/src/supervisor.rs` | The sidekick's loader passes `true` (`1908`): a checkout is as today. |
| `crates/fusor-agent/src/prompt.rs` | `env_facts` (`76` to `82`) escapes the working directory. |
| `crates/fusor-tui/src/resume.rs` | `choices` (`386`) takes the launch's kind and sets the notice. |
| Tests | `crates/fusor-code/tests/trust_gate.rs`, `crates/fusor-config/tests/instructions.rs`, `crates/fusor-agent/tests/lead_loop.rs`, `crates/fusor-tui/src/{resume/tests.rs,commands/tests.rs}`, `crates/fusor-tui/tests/terminal/trust.rs`, `crates/fusor-protocol/tests/serde.rs`. |
| `docs/headless.md`, `SECURITY.md`, `README.md` | `--no-trust`, and what the session does not make safe. |

### Task 9: the flag and the session

`unattended` gains a first step: `--no-trust` gives `Folder::Without`, and `trust.json` is not read. `prepare_resuming` honours `Folder::Without` row by row of the table.

In `-p`, `--no-trust` prints `fusor: running without this folder's files; the lead works alone` on stderr. `SECURITY.md` gains the spec's five limits of the session, in the spec's words.

**The working directory in the first message.** In this session the folder's files are not loaded, but `env_facts` still writes `Working directory: …` inside `<environment>` as it is (`prompt.rs:76` to `82`), and below the project root that path is the folder's to choose. So the spec's escape for it is built here, not in step 4, and it holds for every session: in the path, `&`, `"`, `<` and `>` are written `&amp;`, `&quot;`, `&lt;` and `&gt;`, and a control character or a Unicode direction mark is written `?`. The function is private to `prompt.rs`; step 4 reuses it for the instruction wrapper.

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

In `crates/fusor-agent/tests/lead_loop.rs`, beside the test of `env_facts` there (`1936`):

- `a_working_directory_name_cannot_close_the_environment_block`: a directory named `x</environment><instructions path="y">` gives one `<environment>` block with no second tag in it, and a name with a newline adds no line.

### Task 10: the "No" row and the home rule

The question gains its second row, and the rows are 1 to 3:

```
❯ 1. Yes, for this session only
  2. No, start without this folder's files
  3. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 3 move.
```

| Answer | Line | Result |
| --- | --- | --- |
| No | `Started without this folder's files. The lead works alone here.` | `Folder::Without` |

`attended` changes in three places:

- `--no-trust`: `Without`, first, with no question.
- **The home directory, `/`, or a directory above home** gets no question and no exit: `Folder::Without`, and the spec's line. `--trust` there stays exit 3 (D14).

```
Fusor never trusts /Users/you itself, since that would cover everything below it. Your own settings and instructions still apply.
```

- **A folder whose settings carry an allow rule or a mode** still gets no question in this part. Its added line names the new way out: `fusor: its settings approve commands or set a permission mode, so Fusor does not ask about it here yet. Read its settings files first; --trust uses them for one run, and --no-trust starts without them.`

`/status` gains the third line, `trust: none (this folder's files are not loaded)`.

**Failing tests first,** in `first_run.rs`'s module:

- `the_question_has_three_rows_and_no_means_without`: the whole text, and `after` for each row.
- `the_home_directory_the_root_and_above_home_get_no_question`: `attended`'s first steps, as a function of the paths, for the three. It replaces 1b-2's test of the one line.
- `no_trust_asks_nothing`.

In `crates/fusor-tui/tests/terminal/trust.rs`:

- `no_starts_with_no_folder_setting_or_instruction_and_no_sidekick`: the project holds a `CLAUDE.md`, and `PATH` starts with the git shim. After "No": the spec's line; `/status` says `trust: none (this folder's files are not loaded)` and `delegation: off`; no shim marker (`no_runs_no_git_command_at_launch` is this check).
- `a_folder_allow_rule_does_not_apply_after_no`: `fusor --no-trust` in a project whose settings hold `Bash(touch *)`. The scripted `Bash` call brings an approval prompt and makes no file. It uses the flag because this part does not ask in such a folder; 1b-4 adds the same check through the "No" row.
- `the_home_directory_starts_without_a_question_and_says_why`: started in the rig's home directory. No question is drawn. The output holds the spec's line. The chat reaches `ready (`, and `/status` says `trust: none (this folder's files are not loaded)`.

### Task 11: the resume, the nested repository

`resumable` reads the session's journal. A `FolderFiles { loaded: false }` entry and a launch with the files, or no entry and a launch without, is exit 2 with the spec's line, the path shown safely. A journal that cannot be read is refused for both kinds of launch, with a line that says so (changed after the review: it used to count as "with the files"); a session with no journal, or none of these entries, counts as "with the files".

`OnDemand::new` gets `Trusted.tree` as `nested_repositories` (D11): true for `--trust` and for a `dirs` entry, false for session trust.

**Failing tests first.**

- `a_resume_across_trust_states_is_refused_both_ways_and_says_why` (`launch.rs` tests, beside the resume tests there): `resumable` on a store with one session of each kind, called for each kind of launch: two refusals with the exact lines, two passes.
- `continue_refuses_a_newest_session_of_the_other_kind_and_never_an_older_one` (the same module): two sessions, the newer without the files. `fusor_tui::resume::latest` gives the newer, and `resumable` refuses it.
- `the_picker_marks_a_session_of_the_other_kind_and_cannot_choose_it` (`crates/fusor-tui/src/resume/tests.rs`): the row's notice is the line without `fusor: `, and Enter on it gives `Picked::Open`.
- `a_session_that_only_recorded_its_folder_files_has_no_supervisor_records` (`fusor-supervisor`, beside `has_supervisor_records`).
- `the_folder_files_entry_round_trips` (`crates/fusor-protocol/tests/serde.rs`).
- `no_instruction_file_loads_on_demand_from_a_nested_repository` (`crates/fusor-config/tests/instructions.rs`): `vendor/lib/.git` and `vendor/lib/CLAUDE.md` exist. With `nested_repositories` false, a touch of `vendor/lib/src/a.rs` loads nothing from `vendor/lib` or below, and `vendor/CLAUDE.md` still loads. With true, it loads as today.
- `status_says_the_folders_files_are_not_loaded` (`crates/fusor-tui/src/commands/tests.rs`, at the end of the file).

### The fix round of 1b-3

After the review of this part. The spec's lines 35 and 36 hold the two rulings.

- **A folder's `.fusorignore` can only add** (line 35). `SessionIgnore::load_adding_only` (`fusor-git/src/fusorignore.rs`) compiles the person's file and the folder's apart, the folder's without its `!` lines, and a path is listed when either lists it; `dropped_negations` counts the lines dropped. `prepare_resuming` calls it for `Folder::Without` and `SessionIgnore::load`, unchanged, otherwise. Tests: four in `fusor-git/tests/fusorignore.rs`, and `a_folders_fusorignore_can_only_hide_more_without_the_folders_files` (`trust_gate.rs`).
- **A person-scope instruction read that resolves inside the folder is skipped** (line 36). While the project root is not trusted, `load_launch_instructions` gives its loader a `Shut` (`fusor-config/src/instructions.rs`): the resolved root, and the person's configuration directories inside it. The loader's `read` and `imports.rs`'s `import` ask it about each resolved path before anything is opened, and a skip is a `FolderSkip` in `ParseReport::folder_skips`. Tests: four in `fusor-config/tests/instructions.rs`, and `a_persons_instruction_files_bring_in_no_folder_file_without_the_folders_files` (`trust_gate.rs`).
- **What was left out is said.** `fusor-code/src/no_files.rs` (new) builds one line for each skip and one for dropped `!` lines. `prepare_resuming` prints them and adds them to `FirstRun.notes`. Test: `what_a_session_without_the_folders_files_left_out_is_among_the_first_notes` (`launch.rs`).
- **The resume note is escaped.** `fusor_agent::tag_escaped` is `env_facts`'s escape made public, and `fusor_tui::resume::cwd_note` applies it to both directory names. `env_facts` adds one clause when it wrote an entity, so the model can read the name back; any other path is sent as before.
- **A new session loads nothing on demand:** `a_new_session_without_the_folders_files_loads_nothing_on_demand` (`trust_gate.rs`), with a `--trust` run of the same fixture as its control.
- **The home directory's line is a first note of the chat too** (`first_run::broad_note`), and `Started without this folder's files…` is printed only by a launch that started, so a refused `--no-trust --continue` does not say it. Tests: `the_home_directory_starts_without_a_question_and_says_why` and `a_refused_continue_does_not_say_it_started_without_the_folders_files` (`terminal/trust.rs`).
- **The not-trusted line names `--no-trust`:** `` … Run `fusor trust /path` to trust it, pass --trust to trust it for this run only, or pass --no-trust to start without its files. `` `print_mode_never_asks_and_exits_3` and two terminal tests pin the new text.
- **After the lead's rulings on the fix round.** `Shut::new` gives none for a root too broad to trust, so the home directory's session loads the person's own files, imports and links as before. A skip is no longer in `file_errors`, so it does not bring the general line; `fusor config report` adds `folder_skips_as_errors` to its list. `cwd_note` is the chat's rendering, with the names as they are, and `cwd_system_note` is the escaped one for the system block. `-p --no-trust` prints its line once the launch is past its checks. Tests: `a_project_too_broad_to_trust_shuts_none_of_the_persons_files`, `a_persons_configuration_directory_inside_an_ordinary_project_is_still_the_persons`, `a_session_in_the_home_directory_loads_the_persons_own_files_wherever_they_are_kept`, `print_mode_says_it_runs_without_the_folders_files_only_past_its_usage_checks`.
- **After the re-review and the bot's review.** `Shut::holds` walks a person-scope path a link and a component at a time (`ReadFs::read_link`) and holds it when any step is inside the root; the own-directory exception is gone. `folder_files_notice` keeps three states of a journal apart and refuses an unreadable one both ways. The picker's `height` is counted at each width and `frame` asks for a larger window when it does not fit. The resume note for the model carries the first message's clause. The trust-file error names `--no-trust`. The terminal rig makes its Fusor home mode 0700.

### Verifying 1b-3

```
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-code --bin fusor resum
cargo test --locked -p fusor-code --bin fusor first_run
cargo test --locked -p fusor-config --test instructions
cargo test --locked -p fusor-protocol
cargo test --locked -p fusor-agent --test lead_loop
cargo test --locked -p fusor-supervisor --lib
cargo test --locked -p fusor-tui --lib
cargo test --locked -p fusor-code --test headless
cargo clippy --locked --workspace --all-targets -- -D warnings
```

Integrator only: `cargo test --locked --workspace`; `cargo test --locked -p fusor-tui --features test-rig --test terminal`.

### Out of scope for 1b-3

The rules shown. The guard. The remembered row. The rest of the spec's step 4: the instruction wrapper's scope, tags and paths.

### How the reviewer checks 1b-3

- Each row of the table "A session without the folder's files" maps to a line of `prepare_resuming`. `grep -n 'Folder::Without\|TrustState::Untrusted' crates/fusor-code/src/launch.rs`.
- `UserRepo::discover` is behind the check, and the git shim test fails when the check is removed.
- `fusor config report`, `fusor setup` and `fusor trust` do not call `first_run`.
- An older build that meets a `folder_files` entry cannot read that journal and resumes with the folder's files if it is trusted there. This is noted, and it is the same class as the spec's accepted loss of `folders`.
- 2a-1's two changes in `launch.rs` are still there after this part: `plan` at the models, and the two one-line notes.

## Part 1b-4: the folder's rules shown, and the refused rebuild

**Lane B. Base:** `main` after 1b-3.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/accepted.rs` | `new_rules`, `removed_rules`; `counted()` over all three files; `shown()` with the mode first and the rules broadest first. Five tests more in `tests/accepted.rs`. |
| `crates/fusor-config/src/fs.rs`, `src/lib.rs` | `OnceFs`, and its export. 2 tests. |
| `crates/fusor-code/src/first_run.rs` | `Accepted`, `accept`, `load_checked`; the question's second form; the question in a folder with rules. 9 tests. |
| `crates/fusor-code/src/headless.rs` | `LoadOptions`; `policy_loader` loads through `load_checked`. Six tests in its module. |
| `crates/fusor-code/src/launch.rs` | The launch's own load goes through `load_checked` (`281`); fills the two new options (`427` to `437`); the guard's line at both places (`281`, `438` to `441`); the channel for the chat. |
| `crates/fusor-tui/src/lib.rs` | `FirstRun.told`; the loop's arm. One test. |
| `crates/fusor-tui/tests/terminal/trust.rs` | 3 tests. |
| `README.md`, `SECURITY.md`, `CHANGELOG.md` | The rules in the question; what a change during a session does. |

### Task 12: the comparison

Build `new_rules`, `removed_rules`, `Accepted` and `accept` as "The folder's rules and the accepted rules" gives them. No git command is run: all three settings files count (the spec's line 38).

**Failing tests first.** In `crates/fusor-config/tests/accepted.rs`:

- `a_rule_moved_to_another_file_is_the_same_rule`: `new_rules` after the move is empty.
- `two_rules_that_differ_in_a_hidden_character_are_two_rules`: one allow text with U+200B and one without: `new_rules` gives one.
- `a_changed_mode_is_a_new_rule_and_a_removed_rule_is_not`.
- `the_local_file_counts_like_the_other_two`, and `a_local_default_is_the_folders_mode_and_hides_the_one_below_it`: a `default` in the local file is the folder's mode, so nothing is shown or accepted, and taking the local file away makes the mode below it new.

In `first_run.rs`'s module:

- `the_rules_accepted_are_the_rules_the_question_drew`: `accept` is given the drawn rules, a rule is then written to the folder's file, and the accepted set does not hold it.
- `the_local_settings_file_is_accepted_and_guarded_like_the_other_two`: in a real repository that does not track the file.

### Task 13: the guard

Build "The guard during a session": `OnceFs`, `load_checked`, the two fields of `LoadOptions`, and the two loads that go through `load_checked`. `accept` is called by `unattended` and `attended` once trust is given: with the drawn rules after a question, and with `None` for `--trust`. A folder trusted through a `dirs` entry gets `accepted: None` and no guard (R1).

**Failing tests first.** In `fs.rs`'s test module:

- `a_second_read_of_a_path_gets_the_first_reads_bytes`: a file is read through a `OnceFs`, rewritten on disk, and read again through the same `OnceFs`, by `read` and by `read_bounded`: the first bytes both times. A new `OnceFs` gives the new bytes.
- `a_second_read_of_a_path_gets_the_first_reads_error`: a path that was missing at the first read is still missing at the second, after the file is made.

In `first_run.rs`'s module, with a test `ReadFs` that wraps `StdFs`, counts the reads of each path, and runs a hook after the first read of `.claude/settings.json`:

- `a_rule_written_between_the_check_and_the_load_is_not_applied`: the folder holds one accepted allow rule. The hook writes a second allow rule into the file. `load_checked` returns settings whose allow rules are the accepted one alone, and the inner filesystem saw one read of each of the folder's three files. The next call of `load_checked` is `Err(GainedRule)`. With the `OnceFs` taken out, the first call returns the second rule and the test fails.
- `the_launchs_own_load_refuses_a_mode_that_was_not_accepted`: nothing accepted but an allow rule; the folder's file gains `acceptEdits`. `load_checked` is an error, so no mode comes from that load.

In `headless.rs`'s module. Each builds the loader for a temporary folder, calls it once, changes a file and calls it again:

- `a_rule_added_during_a_session_is_not_applied_and_the_person_is_told`: the second call is an error, and `told` got the spec's line once. A third call over the same files tells nothing more. After the rule is taken out again the call succeeds.
- `a_rule_removed_during_a_session_is_applied`: the second policy lacks the rule.
- `a_mode_changed_during_a_session_is_not_applied`: it is an error.
- `a_rule_moved_to_another_file_during_a_session_is_applied`.
- `a_rule_added_to_an_untracked_local_file_is_not_applied`, and the four ways a repository can own a local file that git calls untracked: `a_local_file_that_a_checkout_adds_is_under_the_guard`, `a_local_file_tracked_under_another_letter_case_is_under_the_guard`, `a_local_file_behind_a_tracked_link_is_under_the_guard`, `a_local_file_in_a_submodule_is_under_the_guard`.
- `a_rule_that_lands_before_delegation_starts_exits_2` (and nothing is told), and `a_rule_that_lands_after_delegation_started_is_told_to_the_person`.
- `a_session_with_nothing_accepted_has_no_guard`: `accepted` is `None`, as it is without the folder's files and for a folder trusted by `fusor trust`; a new rule in the folder is not an error.

In `launch.rs`'s test module: `a_first_build_that_meets_the_guard_says_to_run_fusor_again_and_exits_2`, for the launch's own load and for the first build.

In `crates/fusor-code/tests/trust_gate.rs`: 1a's pin `print_mode_after_fusor_trust_runs_on_a_recloned_folder_and_with_a_new_rule` passes unedited.

In `crates/fusor-supervisor/tests/approvals.rs` nothing changes: the existing test of a reload that fails (`1670`) already holds what the supervisor does with the error.

In `crates/fusor-tui/src/tests.rs`: `a_line_the_launch_says_later_becomes_a_note`.

### Task 14: the question in a folder with rules

`trust_question` takes the rules, `trust_question(folder, cwd, rules: &FolderRules)`, and `attended` asks in every untrusted folder that is not too broad. The refusal with its added line (Tasks 8 and 10) is removed.

**The first form** gains the spec's sentence, which is now true:

```
Fusor will load this folder's instruction files, including ones added later,
and the model reads them as your own instructions. Its settings approve no
command and set no permission mode today. If that changes, Fusor asks before
using them.
```

**The second form,** in a folder whose settings carry rules:

```
Do you trust the files in this folder?

  /Users/you/src/app

This folder's settings would let Fusor act without asking you:
  permission mode   acceptEdits                  .fusor/settings.json
  allow rule        Bash(python3 *)              .claude/settings.local.json
  allow rule        Bash(npm run deploy:*)       .claude/settings.json

A command an allow rule approves runs with no question, and can run code
from this folder. Fusor will also load the folder's instruction files, and
the model reads them as your own instructions. Trust only code you know.

  1. Yes, for this session only
  2. No, start without this folder's files
  3. Quit

No row is marked. Press ↑ ↓ or 1 to 3, then Enter.
```

- The rules are `rules.shown()`, from all three files. Each text goes through `shown_rule`. The mode is Fusor's own word and has its own row, first. Then every broad rule (`Breadth::Bare`, shown as the bare name, `Breadth::Wild` and `Breadth::Path`) on a row of its own, however many. Then five specific rows at most (`RULES_SHOWN`), then one line that counts the other specific rules, names their files and says to read them: `and 3 more, in .claude/settings.json and .claude/settings.local.json. Read those files before you answer.` The file names are `PROJECT_SETTINGS_FILES`' own.
- **No blank line follows `This folder's settings…`.** With it, the tallest question short rules can make (a launch from below the folder, a mode, five rules, and a count line that names three files and wraps) is 25 lines at 80 columns and would ask for a taller window on a 24-row terminal. Without it that case is exactly 24.
- Any rule gives the second form, with `marked: None`. No rule gives the first, with the mark on the first row, unless a settings file could not be read: then no row is marked either, and the file's line reads `fusor: FILE in this folder could not be read (WHY). Fusor skips it, and will not apply a rule from it if it can be read later.`
- After "this session", `accept` gets these same rules.

**Failing tests first,** in `first_run.rs`'s module:

- `a_folder_with_an_allow_rule_or_a_mode_shows_them_and_marks_no_row`: two folders, one for each kind; each gives the second form and `marked: None`.
- `the_rules_are_shown_cut_and_with_control_characters_replaced`: an allow rule of 200 characters holding `\x1b[2J`, a newline and U+202E: its row is 80 characters of text with `?` in their places.
- `a_folders_env_is_not_shown_and_not_counted`: a folder with an allow rule and an `env` entry named `ENV-CANARY` with the value `SECRET-CANARY`: neither word is in any line.
- `more_than_five_rules_are_counted`: twelve rules give five rows and the count line, `and 7 more, in .claude/settings.local.json. Read that file before you answer.`
- `five_harmless_rules_cannot_hide_a_mode_or_a_broad_rule`, `the_broadest_rules_are_drawn_ahead_of_the_narrow_ones`, `the_count_line_names_the_files_the_other_rules_are_in` (the tallest case is 24 lines), `a_file_that_could_not_be_read_leaves_no_row_marked`.
- `the_first_form_says_fusor_asks_if_that_changes`: the whole text.

In `crates/fusor-tui/tests/terminal/trust.rs`:

- `a_folder_with_an_allow_rule_is_asked_and_enter_alone_does_nothing`: the rules are on screen and no row is marked. Enter: nothing. `1`, a wait for the mark, Enter: the chat opens. It replaces 1b-2's test of the refusal.
- `a_folder_allow_rule_does_not_apply_after_no`, now through the "No" row.
- `clear_after_the_folder_gained_a_rule_says_to_run_fusor_again`: session trust, then a rule written to `.claude/settings.json`, then `/clear`: the guard's line, and exit 2.

### The fix round of 1b-4

After the review of this part, which found two major and six minor problems. The spec's lines 38 and 39 hold the two rulings; where this section and the text above differ, this section is what was built.

- **The local settings file is guarded like the other two** (line 38). `fusor-git/src/tracked.rs` and `tracks` are gone, and so is `Accepted.local`: `FolderRules::counted()` takes no argument and counts all three files, and no git command is run for the trust decision. Parts 1c-1 and 1c-2 therefore reuse no answer of git's: the record, the launch check and the change question count the same three files. Tests: `the_local_settings_file_is_accepted_and_guarded_like_the_other_two` (`first_run.rs`); in `headless.rs`, in place of `an_untracked_local_file_is_outside_the_guard_and_a_tracked_one_is_inside`, the plain case and the review's four (`a_rule_added_to_an_untracked_local_file_is_not_applied`, `a_local_file_that_a_checkout_adds_is_under_the_guard`, `…tracked_under_another_letter_case…`, `…behind_a_tracked_link…`, `…in_a_submodule…`); `a_local_settings_file_the_model_wrote_approves_nothing_after_clear` (`terminal/trust.rs`).
- **The mode always, the broadest rules first, the files named** (line 39). `FolderRules::shown()` gives the mode first and the allow rules by `breadth`; `trust_question` draws the mode's row outside `RULES_SHOWN`, and the count line names the files. Tests: `the_rules_are_shown_broadest_first_whatever_order_the_folder_wrote_them_in` (`tests/accepted.rs`); `five_harmless_rules_cannot_hide_a_mode_or_a_broad_rule`, `the_broadest_rules_are_drawn_ahead_of_the_narrow_ones`, `the_count_line_names_the_files_the_other_rules_are_in` (`first_run.rs`); `five_harmless_rules_do_not_hide_a_mode_or_a_broad_rule_on_a_real_terminal`.
- **A rule that lands before delegation starts exits 2, with one line.** `start_delegation` maps `SupervisorError::Policy` with the guard's reason through `first_run::launch_failure`. The loader tells the person of a refused rebuild only once delegation has started (`Accepted.started`, set by `start_delegation`), so the launch's line is the only one. Tests: `a_rule_that_lands_before_delegation_starts_exits_2`, `a_rule_that_lands_after_delegation_started_is_told_to_the_person`.
- **After the review bot's two findings on the pull request.** (1) No broad rule is ever behind the count line: `breadth` classes each allow entry, `trust_question` draws every `Bare` and `Wild` rule and caps only `Specific` ones, and a question taller than the window asks for a taller one. Tests: `a_rule_is_broad_when_it_is_a_bare_name_or_its_pattern_holds_a_wildcard` (`tests/accepted.rs`); `no_bare_name_is_ever_behind_the_count_line`, `every_wildcard_rule_is_drawn_and_only_specific_rules_are_counted` (`first_run.rs`); `thirty_wildcard_rules_are_all_drawn_once_the_window_is_tall_enough` (`terminal/trust.rs`). (2) An accepted mode that the folder drops, or makes stricter, is not refused and is said: `load_noting` returns a `ModeMoved`, and `mode_moved_line` gives the launch one line when the mode in force is no longer what the accepted folder mode gave (`Accepted.mode_said` keeps it to once). Tests: `a_folder_mode_dropped_after_it_was_accepted_leaves_the_persons_own_mode_and_says_so`, `a_folder_mode_made_stricter_after_it_was_accepted_applies_and_says_so` (`launch.rs`). (3) By a further ruling, a path rule is broad too: `Edit(src)` can name a directory, and the disk is not asked, so `Breadth::Path` rules are always drawn and only exact commands are capped. The trailing-`/` test of the first fix is gone, since every path rule is drawn. Tests: `every_path_rule_is_drawn_and_only_exact_commands_are_counted` (`first_run.rs`), and `Edit(src)` in the terminal test of the thirty rules. Not built: a line for a folder `deny` or `ask` rule that the folder drops. Those rules are outside the accepted set (`folder_rules` reads `allow` and `defaultMode` only), so a later part must count them before anything can be said.
- **The blank line under `This folder's settings…` stays out.** It was weighed again after the review: the tallest ordinary question is exactly 24 lines at 80 columns without it and 25 with it, so the line would be the difference between fitting a 24-row terminal and not. `the_count_line_names_the_files_the_other_rules_are_in` pins the 24.
- **After the merge with part 2b.** The order at a first run is the trust question (with the rules where the folder has them), the key step, the launch question, the defaults question. `a_folder_with_rules_answered_yes_meets_the_defaults_question_with_only_the_persons_pairs` (`terminal/models.rs`) holds it for a folder with rules that also names a `model`: no row of the defaults question is the folder's, and the accepted rule is in force in the chat. The way of `every_way_out_of_a_launch_leaves_the_terminal_as_stty_found_it` that is refused before the question reaches it with `TERM=dumb`, since a folder with rules is asked.
- **A file that could not be read marks no row,** and its line says what a trusted load and the guard do. Tests: `a_file_that_could_not_be_read_leaves_no_row_marked`, `a_file_mended_after_the_question_was_drawn_brings_no_rule_in`.
- **The launch's own load is pinned at the launch.** `the_launchs_own_load_stops_a_launch_whose_folder_gained_a_mode` (`launch.rs`) changes the folder between `accept` and the load through a test-only hook, `first_run::AFTER_ACCEPT`, and tells the two stops apart by the sandbox refusal (exit 4) that follows the load.
- **A stricter mode applies.** `first_run::gained` leaves out a mode stricter than the accepted one by `mode_is_stricter`, and keeps the `plan` and `dontAsk` pair as new. Tests: `a_stricter_mode_added_later_applies_and_a_looser_one_is_refused`, `a_stricter_mode_does_not_excuse_a_new_allow_rule`.
- **Trust from `--trust` is told to run without it.** `Accepted.by_flag`, `launch_failure(reason, by_flag)` and `told_line(by_flag)`. Tests: `the_guards_lines_say_to_run_without_the_flag_when_the_flag_gave_the_trust`, `a_session_trusted_by_the_flag_is_told_to_restart_without_it`.

### Verifying 1b-4

```
cargo test --locked -p fusor-config
cargo test --locked -p fusor-code --bin fusor during_a_session
cargo test --locked -p fusor-code --bin fusor first_run
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-supervisor --test approvals
cargo test --locked -p fusor-tui --lib
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
```

Integrator only: `cargo deny check`; `cargo test --locked --workspace`.

### Out of scope for 1b-4

Storing the rules. The remembered row. `fusor-policy`.

### How the reviewer checks 1b-4

- `git diff --stat` shows no file under `crates/fusor-policy`, and `Cargo.lock` is unchanged.
- `folder_rules` returns values and nothing reads them into a `MergedSettings`.
- No git command is run for the trust decision: `git diff --stat` shows no file under `crates/fusor-git`.
- `accept` after a question reads no file of the folder: it is given the rules the question drew.
- **No load of the folder's settings is unchecked.** `grep -rn 'load_settings(' crates/fusor-code/src` shows it called from `load_checked`, from tests, and from two places that hold no accepted rules: `config_cmd.rs` (until 1c-2) and `setup.rs`, which loads no folder file. `launch.rs` and `headless.rs` no longer call it. In `load_checked` the check and the load read through one `OnceFs`.
- The loader's error text and the told line hold no text from the folder.
- **Nothing from the folder is printed but what the spec allows.** Read `trust_question`: every folder string passes `shown_safely` or `shown_rule`, and the file column comes from `PROJECT_SETTINGS_FILES`.
- With the git shim on `PATH`, no marker exists while the question is up.

## Part 1c-1: the trust file and its commands

**Lane B. Base:** `main` after 1b-4.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-config/src/trust.rs` | `folders`; `FolderRecord`, `Lookup`, `lookup`, `remember`, `forget`, `narrow`, `entries`; `TrustError::TooManyRules` and `TrustError::Busy`; the lock; `parse`, `save`, `update`. |
| `crates/fusor-config/tests/trust.rs` | 16 tests. One existing test gains a file name. |
| `crates/fusor-code/src/main.rs` | `Trust { dir, list, forget }` (`61`). |
| `crates/fusor-code/src/trust_cmd.rs` | `list`; `forget`. `run` is not changed: `fusor trust DIR` writes what it writes today (R1). |
| `crates/fusor-code/src/headless.rs` | `--trust` takes an optional PATH (`396` to `398`). |
| `crates/fusor-code/src/first_run.rs` | The PATH check. |
| `crates/fusor-code/tests/trust_gate.rs` | 5 tests. |
| `README.md`, `docs/headless.md` | The two flags; `--trust PATH`. |

### Task 15: the record

Build "The trust file". Nothing calls `remember` in this part but tests.

**Failing tests first,** in `crates/fusor-config/tests/trust.rs`:

- `a_file_without_the_folders_key_still_loads`.
- `a_remembered_folder_is_found_by_its_path`: `Lookup::Folder` with its rules.
- `a_symlink_to_a_remembered_folder_is_trusted`.
- `a_directory_placed_at_a_remembered_path_is_the_same_folder`: a second directory is renamed into place over the first, so both existed at once and no inode can be reused: the lookup is still `Lookup::Folder` with the old rules. Nothing of the directory is compared (R2); the launch check then compares the rules.
- `a_nested_directory_below_a_remembered_folder_is_not_covered`: `Lookup::None` for a directory below.
- `a_dirs_entry_at_or_above_the_folder_wins_over_its_record`: `Lookup::Tree`, for an entry equal to the folder and for one above it (R1).
- `the_stored_rules_are_sorted_and_without_duplicates`: the file's `rules` array, read as JSON.
- `a_folder_past_the_cap_cannot_be_remembered`: 201 rules, and 200 rules whose text passes 16 KiB: `TooManyRules`, and the file is unchanged.
- `a_bad_folders_key_or_a_record_without_well_formed_rules_makes_the_file_corrupt`: a relative key; the home directory as a key; a record with no `rules`; `rules` that is a string; a rule of an unknown kind; a mode that is no mode.
- `a_folder_forgotten_while_a_question_was_up_stays_forgotten`: store A loads. Store B, another value over the same file, forgets folder X and rewrites folder Y's record to fewer rules. Store A then remembers folder Z. The file holds Z, does not hold X, and Y's record holds the fewer rules.
- `trust_dir_keeps_the_folders_that_are_on_disk`: after `remember` through one store, `trust_dir` through another that loaded earlier leaves the record in the file.
- `a_directory_forgotten_by_another_store_is_not_written_back`: the file holds a `dirs` entry for X. Store A loads. Store B forgets X. Store A trusts Y with `trust_dir`. The file holds Y and not X, and A's own `state_for(X)` is untrusted. With today's `update` the file holds X again.
- `a_write_waits_for_the_lock_and_gives_up_with_nothing_written`: the test opens `trust.lock` itself and locks it. `remember`, `forget` and `trust_dir`, each with the wait set to 100 milliseconds through a crate-private function, give `TrustError::Busy`, and the file's bytes are unchanged. After the test unlocks, each succeeds.
- `writers_that_finish_together_all_land`: eight threads, each with its own store loaded before any writes, start on one barrier and each trust a different directory. The file holds all eight. It is run 20 times in the test.
- `narrow_only_takes_rules_away`: a record with rules {a, b}. `narrow` with {a, c}: the record is {a}. `narrow` for a folder with no record writes nothing and makes no record. `narrow` through a store that loaded before another store forgot the folder leaves it forgotten.
- `the_lock_file_is_private_and_empty`: after a write, `trust.lock` is mode 0600 and has no bytes.

The existing `unknown_content_kinds_survive_a_rewrite` (`392`) and `trust_dir_keeps_entries_another_process_wrote` (`258`) must pass unchanged. One existing test is edited: `trust_file_is_private` (`231`) lists the files in the Fusor home after a write, and its list becomes `trust.json` and `trust.lock`. Every other existing test passes unchanged.

### Task 16: `fusor trust --list` and `--forget`

- `fusor trust [DIR]` is not changed. It writes a `dirs` entry and nothing else.
- `fusor trust --list` prints one line for each path of `dirs` and `folders` (D15). `missing`: the path does not exist. `new rules`: a `folders` record whose folder has a rule its record does not. It asks git about the local file only for a `folders` record whose folder is found. A `dirs` entry has no state but `missing`.
- `fusor trust --forget [DIR]` removes the `dirs` entry and the record for DIR's folder: the project root found from DIR, or DIR as written when it no longer exists. It prints `Forgot /a/b.` When a `dirs` entry above still covers it, it prints `/a/b is still trusted through /a.` With nothing to forget it prints `/a/b was not remembered.` and exits 0.
- `--list` with DIR or with `--forget` is the parser's usage error.
- Every path in these lines goes through `shown_safely`.

**Failing tests first,** in `trust_gate.rs`:

- `fusor_trust_dir_still_covers_the_tree`: after `fusor trust PARENT`, `-p` in a repository below it runs.
- `fusor_trust_records_no_rules`: after `fusor trust` in a folder whose settings hold an allow rule, the file holds the `dirs` entry, no record for the folder, and no rule.
- `forget_removes_the_folder_and_says_when_a_parent_still_covers_it`.
- `forget_matches_a_path_that_no_longer_exists_as_written`.
- `list_marks_a_missing_folder_and_a_folder_with_new_rules`: a `trust.json` written by hand with one `dirs` entry, one `dirs` entry whose path is gone, one record whose folder has the same rules and one whose folder gained a rule: four lines, with the two states and the two coverings.

### Task 17: `--trust PATH`

`trust: Option<Option<PathBuf>>` with `num_args = 0..=1`. Fusor takes no positional argument, and a subcommand after `--trust` is already an error today (`main.rs:49`), so no command line that works today changes its meaning. The check, after the too-broad check of the folder: PATH, joined to the working directory and resolved, must be the folder or a directory above it that is not too broad. Else exit 2:

```
fusor: --trust names /x, but this session runs in /y.
```

**Failing tests first,** in `trust_gate.rs`:

- `trust_with_a_path_must_name_this_folder`: the folder itself, by `--trust PATH` and by `--trust=PATH`, runs; a directory above it runs; a sibling is exit 2 with the line; the home directory is exit 2; a path that does not exist is exit 2.
- The existing `trust_flag_grants_one_run_without_persisting` and `trust_flag_refuses_the_home_directory` pass unchanged.

### The fix round of 1c-1

After the review of this part, which found one major and six minor problems. Where this section and the text above differ, this section is what was built.

- **The home rule, as built.** A Fusor home that group or others can write, or that another user owns, is refused (`TrustError::Insecure`) only when it holds a `trust.json`, or when Fusor is about to write one or take the lock: `read_file` checks the directory only once the file exists, and `lock_within` and `update` check it before every write. Before this part, `load` checked the directory whether or not the file was there, so a hand-made `~/.fusor` with mode 0775 stopped every launch. A missing file grants nothing, so nothing is trusted from such a home either way.
- **The warning.** Settings (a provider's base URL among them) are read from that directory all the same, so every launch of a session says one line when `TrustStore::open_home` finds it open: `main` prints it on stderr before anything else (`trust_cmd::warn_about_home`), for `-p` and for the chat, and `prepare_resuming` puts it first among the chat's first notes, since the first screen clears stderr. No launch is stopped and no exit code changes. The directory in the `chmod 700` command is one word for a POSIX shell (`shell_word`): the name is made safe for the terminal first and then single-quoted when it holds anything a shell reads, so pasting the command runs nothing else, and a name that held a control character names no directory. `fusor trust`, `setup`, `stats`, `config` and `land` do not say it. Tests: `a_fusor_home_others_can_write_is_said_at_every_launch_and_stops_none`, `a_fusor_home_shown_in_the_warning_is_shown_safely` (`trust_gate.rs`); `a_fusor_home_others_can_write_is_the_first_of_the_chats_first_notes` (`launch.rs`); `a_home_others_can_write_or_that_someone_else_owns_is_open` (`trust.rs`).
- **`--forget` forgets the folder named and its project root.** A saved folder can stop being a project root: `fusor trust` in a folder P with no `.git` saves P, and a `.git` that appears in a directory A above it moves the root to A. `--forget` then looked only for A, said `A was not remembered`, and P's entry stayed and kept everything below P trusted. `trust_cmd::forget` now forgets the project root found from DIR and, when it is another path, the resolved DIR itself, and prints one line for each: `Forgot /a.` or `/a was not remembered.` The `still trusted through` line is said once, for the project root, or else for DIR when only DIR is still covered. So `fusor trust --forget sub` in a project prints two lines where it printed one. Test: `forget_removes_a_saved_folder_that_is_no_longer_a_project_root`.
- **A folder that is gone is found however its path is typed.** `trust_cmd::as_stored` walks the path from the root as the kernel does: each part that exists is resolved before the next is applied, so a `..` after a link climbs from where the link leads (`/work/link/../gone`, with the link to `/other/child`, is `/other/gone` and not `/work/gone`), and `/tmp/x/gone` finds a stored `/private/tmp/x/gone`. From the first part that does not exist, `.` and `..` are taken out as written, and a `..` with no missing part before it climbs the resolved part. The line names the stored path. Tests: `forget_finds_a_missing_folder_however_its_path_is_typed`, `forget_follows_a_link_before_the_dots_after_it` (the review bot's case). No other path in `trust_cmd.rs` or `trust.rs` is cleaned as written: the folder named, the project root, `--trust PATH` and every lookup go through `canonicalize`, and a stored path with `..` in it makes the file corrupt.
- **The lock file must be the person's alone.** `check_lock` looks at the open handle: a `trust.lock` owned by another user, or with any group or other bit (`mode & 0o077`), is `TrustError::InsecureLock` and nothing is written, since whoever can open the file can hold the lock. Its one line names `chmod 600`. `Busy` now reads `waited 5 seconds for the lock on <path>: another fusor may be writing, so try again; if none is running, remove <path>`. Tests: `a_lock_file_others_can_read_or_write_is_refused_with_its_fix`, `a_busy_lock_names_a_next_step`, `a_lock_file_that_is_a_link_is_not_followed` (`tests/trust.rs`); `a_lock_file_others_can_open_stops_a_write_with_one_line_and_its_fix` (`trust_gate.rs`).
- **One folder recorded twice makes the file corrupt.** Two `folders` keys that are one path (`/a/b` beside `/a/b/`, `/a//b` or `/a/./b`) are refused: which record a person meant is not known. **A key repeated letter for letter is not seen:** `serde_json` keeps the last one before `parse` sees the object, and telling would take a deserialiser of our own, which needs `serde` as a dependency of `fusor-config`. So a repeated `dirs`, `folders` or `content` key, and a `folders` path repeated exactly, are last-one-wins, as before. Test: `a_folder_recorded_twice_makes_the_file_corrupt`.
- **`--list` says `unreadable`.** A path whose state cannot be told (a directory above it cannot be searched), and a record with a settings file that is there and was not read (`FolderRules::unread`), are labelled `unreadable`, not left blank. `new rules` wins when both hold. A `dirs` entry's settings are still not read. Test: `list_marks_a_record_whose_folder_or_settings_cannot_be_read`.
- **Tests that kill six mutants:** a `trust.json` that is a pipe, loaded with a time limit (`a_trust_file_that_is_a_pipe_is_an_error_and_is_never_waited_on`: the `O_NONBLOCK` open and the regular-file check); a record past the cap in the file (`a_record_past_the_cap_makes_the_file_corrupt`); a `trust.lock` that is a link (`O_NOFOLLOW`); and `check_directory`, `check_file` and `check_lock` take the effective uid, so `a_directory_a_file_or_a_lock_owned_by_someone_else_is_refused` passes another.
- **Files beyond the table above:** `crates/fusor-code/src/launch.rs` (the first note and its test), `SECURITY.md` and `CHANGELOG.md`. `main.rs` gained the warning's call.
- **Known limits, not fixed.**
  - A build before this one ignores `folders` records and drops them at its next write. It takes no lock, so its write can land between this build's read and rename and one of the two changes is lost. And it writes from its own copy, so it can write back an entry this build forgot.
  - Only the mode bits and the owner are read. An ACL that lets another user write the Fusor home, `trust.json` or `trust.lock` is not seen.
  - With umask 002 a hand-made `~/.fusor` is 0775, and the warning is then said at every launch until `chmod 700`.

### Verifying 1c-1

```
cargo test --locked -p fusor-config --test trust
cargo test --locked -p fusor-code --test trust_gate
cargo test --locked -p fusor-code --test headless
cargo clippy --locked --workspace --all-targets -- -D warnings
```

### Out of scope for 1c-1

Reading the records at launch. The question's first row. Any change to what `fusor trust DIR` writes.

### How the reviewer checks 1c-1

- **A folder cannot pre-seed the trust file.** `trust.json` is opened only under the Fusor home (`trust.rs:135`). `remember` is called from nowhere in this part, and in 1c-2 only from an answer a person gave. No settings key names the file.
- A record's key goes through the checks a `dirs` entry does, and a record without well-formed rules makes the file corrupt.
- Every write reads the file again, under the lock, before it writes: `update` does not read `self.dirs`, `self.content` or `self.folders`, and `save` has one caller.
- The lock is taken before the read and released after the rename, and a write that cannot get it writes nothing.
- `narrow` cannot add a rule or a record: read it against the file it read under the lock.
- `fusor trust --forget` prints from `Forgotten`.
- An older build's rewrite drops `folders` and nothing else: read `save` at the base.
- `fusor trust DIR` still writes `dirs` and no record, and every existing test of `crates/fusor-config/tests/trust.rs` passes unchanged but `trust_file_is_private`, which gained one file name.

## Part 1c-2: remembering, the launch check and the change question

**Lane B. Base:** `main` after 1c-1.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/first_run.rs` | The first row; `row_one_refusal`; the launch check; `change_question`; `unattended`'s stops and the two `-p` texts; a broken `trust.json` goes to the question, for the chat. 16 tests. |
| `crates/fusor-code/src/config_cmd.rs` | The report uses `lookup` (`20` to `41`, `79` to `83`). 2 tests. |
| `crates/fusor-tui/tests/terminal/trust.rs` | 3 tests. |
| `crates/fusor-code/tests/trust_gate.rs` | 6 tests; the existing ones keep passing. |
| `README.md`, `SECURITY.md`, `CHANGELOG.md` | Remembering; what it covers and the one thing it does not (R2); that trust can make itself permanent, in the spec's words. |

### Task 18: the first row

The question gains its first row, `1. Yes, trust this folder (remembered)`. The others become 2 to 4 and the footers say `1 to 4`. In an ordinary folder the mark starts on row 1. Its line:

```
Trusted /Users/you/src/app. Fusor asks again only if its settings change. fusor trust --forget undoes it.
```

Row 1 calls `accept` with the rules the question drew, then `remember` with the accepted rules. The result is `how: Remembered`, `tree: false`, and the view is `TrustView::run_grant_only(folder)` ("The views").

**When the write fails** (the lock was not got in 5 seconds, the disk is full, the file broke while the question was up), nothing is remembered. The answer becomes row 2's: the folder is trusted for this session, with the same accepted rules. Fusor says `Not remembered: <the error>.` and then row 2's line. The same holds for row 1 of the change question.

`row_one_refusal(folder, rules, store) -> Option<String>` gives the reason the row is not offered. The mark then starts on row 2 in an ordinary folder. Rows 2 to 4 keep their numbers.

| Cause | Reason shown |
| --- | --- |
| The folder's owner is not the person | `not offered: this folder belongs to another user` |
| The folder's mode has the bit `0o002` | `not offered: anyone can write to this folder` |
| `trust.json` cannot be loaded | `not offered: ~/.fusor/trust.json cannot be read`. The error and its fix are printed first, as today |
| More rules than the cap | `not offered: this folder has more rules than Fusor remembers (212; the limit is 200)` |
| The path is not UTF-8 | `not offered: this folder's path cannot be stored` |

A folder its group can write (mode `775`) is offered the row (R3).

**Failing tests first,** in `first_run.rs`'s module:

- `an_ordinary_folder_starts_with_the_mark_on_remembered`: the whole four-row text.
- `row_1_is_not_offered_for_a_folder_anyone_can_write_and_is_for_one_its_group_can`: mode `777` and mode `1777` are refused and the mark starts on row 2; mode `775` is offered.
- `row_1_is_not_offered_for_another_users_folder`: the owner check as a function of two ids, as `owner_problem` is tested (`trust.rs:471`).
- `a_folder_past_the_cap_is_not_offered_row_1`.
- `a_folder_whose_path_is_not_utf8_is_not_offered_row_1`: on Linux only, where such a name can be made.
- `a_broken_trust_file_still_offers_this_session`: rows 2 and 3 work and the file's bytes are unchanged.
- `a_remembered_answer_that_cannot_be_written_is_session_trust_and_says_so`: the test holds `trust.lock`. Row 1 gives `how: Session`, the two lines, and no change to the file.

### Task 19: the check at every trusted launch

`attended` and `unattended` use `TrustStore::lookup`:

| Lookup | The chat | `-p` |
| --- | --- | --- |
| `Tree`: a `dirs` entry at the folder or above it | Trusted, as today. Nothing checked, nothing written. `tree: true` | The same |
| `Folder`, no rule new | Trusted. If rules were removed, `narrow` takes them out of the record | Trusted. Nothing is written |
| `Folder`, a rule new | The change question | Exit 3 |
| `None` | The first question | Exit 3 |

Git is asked about the local file only on the `Folder` rows, and after the lookup.

**One read of the folder serves the whole check.** On a `Folder` row the launch reads `folder_rules` once and asks git once. That one value is what is compared with the record, what `narrow` is given, what the change question draws, and what the session holds as its accepted rules. Nothing reads the folder a second time to decide. The launch's later loads go through `load_checked` against that accepted set (1b-4), so a rule that lands after the check is refused and not applied. A `narrow` that fails changes nothing about the launch: the record keeps its extra rule and the next launch tries again.

The `-p` texts:

```
fusor: /Users/you/src/app is not trusted, and -p never asks. Run fusor trust once, or pass --trust for this run, or --no-trust to run without the folder's files.
fusor: the settings in /Users/you/src/app gained rules since you trusted it, and -p never asks. Run fusor there to review them, or pass --trust for this run.
```

**`fusor config report`.** Today it takes `trust_cmd::persisted` and `TrustStore::view()`, which holds `dirs` only (`config_cmd.rs:20` to `27`). Left alone, it would print `Trusted: no, so no repo config was read` (`82`) in a folder the launch trusts. So the report uses `lookup`. It never asks and never writes. On a `Folder` row it counts the rules and loads the settings through `load_checked`, with the record's rules as the accepted set, so the line it prints and the settings it prints come from one read of each file; a `GainedRule` is the third row.

| Lookup | The report prints | It loads |
| --- | --- | --- |
| `Tree` | `Trusted: yes`, as today | the folder's files, as today |
| `Folder`, no rule new | `Trusted: yes (remembered)` | the folder's files, with `TrustView::run_grant_only(folder)` |
| `Folder`, a rule new | `Trusted: remembered, but its settings gained rules, so no repo config was read` | nothing from the folder |
| `None` | `Trusted: no, so no repo config was read`, as today | nothing from the folder |

`--json` gains one key, `trust`, with `listed`, `remembered`, `new rules` or `none`. Its `trusted` key keeps its meaning: whether the folder's files were read.

**Failing tests first.** In `first_run.rs`'s module:

- `a_nested_repository_below_a_remembered_folder_is_asked`.
- `outside_git_a_subdirectory_of_a_remembered_directory_is_asked`.
- `a_removed_rule_asks_nothing_and_asks_when_it_comes_back`: the record after the first launch lacks the rule; with the rule back, the check says new.
- `the_launch_check_reads_the_folder_once`: through a test `ReadFs` that counts reads, the check, the `narrow` and the accepted rules come from one read of each of the three files.
- `a_rule_moved_to_another_file_asks_nothing`.
- `a_changed_mode_is_a_new_rule`.
- `a_remembered_folder_that_grows_past_the_cap_asks`.
- `the_local_settings_file_is_in_the_accepted_rules_tracked_or_not`: in a real repository, once untracked and once committed; its rule is in the record and a rule it gains is new (the spec's line 38).
- `a_folder_trusted_by_fusor_trust_is_never_checked_for_rules`: a `trust.json` written by hand with `dirs` alone, for the folder and for a directory above it. A new allow rule in the folder asks nothing in the chat's check, stops nothing in `-p`, and writes nothing.
- `a_remembered_folders_view_loads_its_instruction_files`: the view of a `Folder` result says `Trusted` for the folder and for a path below it.

In `trust_gate.rs`:

- `print_mode_says_the_new_text_and_exits_3`. The existing `untrusted_dir_exits_3_and_calls_no_model` passes unchanged: it looks for `not trusted` and the path.
- `print_mode_stops_on_a_new_rule_and_says_how_to_review_it`: a `trust.json` written by hand with a `folders` record: exit 3, the second text, no request.
- `print_mode_runs_with_fewer_rules_and_writes_nothing`: `trust.json`'s bytes are the same after the run.
- `a_directory_placed_at_a_remembered_path_asks_only_for_new_rules`: a record with no rules. Another copy of the fixture is renamed into place. With no allow rule in it, `-p` runs. With one, `-p` is exit 3.
- `a_worktree_is_asked_separately`: `git worktree add`; `-p` there is exit 3 while the main checkout runs.
- 1a's pin, `print_mode_after_fusor_trust_runs_on_a_recloned_folder_and_with_a_new_rule`, passes unedited.
- `config_report_says_remembered_and_says_new_rules`: for each of the four rows of the table, the line and the `trust` key; in the third, no folder key is in the report's merged settings.
- The five existing tests of `fusor config report` pass unchanged.

### Task 20: the change question

```
The settings in /Users/you/src/app gained rules since you trusted it.

  new allow rule   Bash(npm run deploy:*)      .claude/settings.json
  new mode         acceptEdits                 .fusor/settings.json

1 rule was removed.

  1. Use them, and remember this version
  2. Use them for this session only
  3. Start without this folder's files this time
  4. Quit

No row is marked. Press ↑ ↓ or 1 to 4, then Enter.
```

- It lists the new rules and only those, each with the file it is in now, made safe, cut and ordered as in the first question: a new mode on its own row, then every new broad rule (bare, wildcard or path), then five rows of new specific rules, then the count line that names their files.
- The removed line is left out when none was removed. It reads `2 rules were removed.` for more than one.
- Row 1 replaces the record with the rules the question drew: the ones the launch check read, counted from all three files. The folder is not read again for it. It is not offered, with the cap's reason, when those rules pass the cap.
- Row 2 is session trust: `Folder::With`, `how: Session`, `tree: false`, with the rules the question drew as its accepted set. That set is in memory and has no cap, so the row is offered where row 1 is not. It says `Trusted /Users/you/src/app for this session.`
- Row 3 is `Folder::Without`.
- Rows 2 and 3 leave the record as it was, so the next launch asks again.
- Row 4, Esc and Ctrl+C are exit 3 with the `Not started:` line.

**Failing tests first:**

- `the_change_question_lists_the_new_rules_and_only_those` (`first_run.rs`): the whole text for one new allow rule, one new mode, one removed and two kept.
- `the_change_question_records_the_rules_it_drew` (`first_run.rs`): after the question is built, another rule is written to the folder's file. Row 1's record holds the rules drawn and not that one.
- `the_change_question_offers_this_session_and_leaves_the_record` (`first_run.rs`): row 2 gives session trust with the rules now, and row 3 gives a session without the files; after each, `trust.json`'s bytes are unchanged. For a folder past the cap, row 1 is not offered and row 2 is.
- `a_new_allow_rule_in_a_remembered_folder_asks_before_it_applies` (rig): row 1 at the first launch. A rule is written to `.claude/settings.json`. The second launch shows the change question with that rule, and the chat has not opened.
- `one_enter_remembers_an_ordinary_folder_and_the_next_launch_asks_nothing_on_a_real_terminal` (rig): one Enter; the spec's line; a second launch reaches `ready (` with no question, and `/status` says `trust: remembered`.
- `git_is_not_run_to_draw_the_first_question` (rig): with the git shim on `PATH`, no marker exists while the question is up. Ctrl+C ends it.

If 2b has merged, this part also adds the release unit's check to `crates/fusor-tui/tests/terminal/trust.rs`; if not, 2b adds it:

- `two_enters_start_a_fresh_repository_and_neither_is_asked_again`: a fresh repository, one key, nothing saved: Enter at the trust question, Enter at the defaults question, the chat. A second launch reaches `ready (` with no question.

### The fix round of 1c-2

After the review of this part, which found three major and six minor problems, two judgement calls, and with five follow-ups from part 1b-4's last review. Where this section and the text above differ, this section is what was built.

- **One function builds the question a launch asks** (`asked`, `first_run.rs`): the first question or the change question, with row 1 offered or not. `attended` calls it, and so do the tests; the test-side copy of that composition is gone. What decides the row beside the rules is a `Standing` (the effective uid, the folder's metadata, whether `trust.json` loaded) that the launch reads once, so a test passes another user at the call the launch makes. `folder_refusal` is the one place the owner and mode rule lives; the question and the answer both call it. A row that is not offered gets no writer at all: `attended` hands `finish` no `Remember`. Tests: `row_1_is_not_offered_for_another_users_folder` (now through `asked`); in the rig, `a_folder_anyone_can_write_is_not_offered_the_remembered_row_on_a_real_terminal`.
- **The folder is checked again before it is remembered** (spec line 40). `Remember::write` resolves the launch's path again and requires the path the question drew, re-runs `folder_refusal` on it, and records through `TrustStore::remember_resolved`, which takes a resolved path, refuses one that no longer resolves to itself (`TrustError::Moved`) and never follows it. A changed owner or mode: `Not remembered: this folder changed while the question was up.` and session trust. Tests: `a_folder_swapped_while_the_question_was_up_is_not_remembered` (`first_run.rs`), `a_resolved_path_is_recorded_as_given_and_one_that_now_leads_elsewhere_is_refused` (`tests/trust.rs`).
- **A path that leads elsewhere stops the launch, at every trusting answer** (the re-review's finding). `TrustAnswer::finish` resolves the launch's path again before row 1 or row 2 of either question is acted on, and requires the path drawn. If it differs: `Not started: this folder changed while the question was up. Run fusor again.`, exit 3, nothing accepted, written or started. The grant is `TrustView::resolved_grant(folder)`, the drawn path as given; `run_grant_only`, which resolves, is left to `--trust`, where no question was up. The launch check's grant for a remembered folder is as given too. Before this, the grant followed the path: a project that is not a repository, moved inside another repository with a link to that repository in its place, opened a chat whose first request held both folders' instruction files; and the plain swap printed `Trusted X for this session.` and then `X.moved is not trusted`. Tests: `a_project_moved_inside_another_repository_stops_every_trusting_answer`, `the_grant_after_an_answer_is_for_the_path_drawn_and_never_resolved_again` (the swap lands between the check and the grant), `a_grant_for_a_resolved_path_is_as_given_and_follows_no_link` (`tests/trust.rs`); in the rig `a_project_swapped_for_a_link_while_the_question_is_up_is_not_remembered` and `a_project_moved_inside_another_repository_while_the_question_is_up_starts_nothing`, each for Enter and for `2` then Enter.
- **The uid the launch reads is pinned on the binary:** `another_users_folder_is_not_offered_the_remembered_row_on_a_real_terminal` launches in `/usr`. It skips, saying why, when run as root or where root does not own `/usr`.
- **Row 1 of the change question replaces and never makes** (spec line 41): `TrustStore::replace_resolved` writes only over a record the file holds under the lock. Tests: `row_1_of_the_change_question_does_not_bring_back_a_folder_forgotten_meanwhile`, `replacing_a_record_never_makes_one`.
- **`Saving…`** is printed before row 1's write and erased when the result is known, so a wait for the lock does not look like a dead screen. Rig: `a_remembered_answer_that_waits_for_the_lock_says_saving`.
- **The pre-check `not offered: ~/.fusor/trust.json cannot be written` is gone.** It was not in the table of Task 18, and it was wrong for a read-only file in a writable directory, which the rename replaces. A write that fails says `Not remembered: <the error>.` as planned. Test: `a_read_only_trust_file_is_offered_row_1_and_the_outcome_is_said_as_it_was`.
- **The cap is said once.** `fusor_config::record_limit` says whether a rule set fits a record and why not; the store and `row_one_refusal` both use it. Tests: `the_limit_of_a_record_is_said_in_one_place`; the boundaries in `a_folder_past_the_cap_is_not_offered_row_1` (200 and 201 with the mode among them; 16384 and 16385 bytes).
- **The launch check is given the resolved folder** and narrows the record under it. Tests: `the_launch_check_narrows_the_record_of_a_folder_reached_through_a_link`; `a_folder_forgotten_between_the_lookup_and_the_narrowing_stays_forgotten`, which fails if the check's write is ever `remember`.
- **Two texts that gave advice that cannot work.** A launch that cannot ask, with a `trust.json` that cannot be loaded, says the error, its fix and `To run once without it, pass --trust, or pass --no-trust to start without this folder's files.`; it no longer says to run `fusor trust PATH`, which cannot write while the file is broken. `-p` in the home directory or above it says `--no-trust` or starting in a project folder, since `fusor trust` and `--trust` are refused there. Tests: `a_launch_that_cannot_ask_with_a_broken_trust_file_says_how_to_run_once` (rig), `print_mode_in_the_home_directory_names_only_what_works` (`trust_gate.rs`).
- **Wording.** Both forms of the question say the instruction files are loaded later too. The count line reads `and N more exact commands, in <files>. Read it first.` (or `Read them first.`): the tail is short so that the line does not wrap with one file's name. A cut rule that holds a wildcard ends `… (+N more, with a wildcard)`. `/status` says `trust: listed` for a `fusor trust` tree and `trust: remembered` for a remembered folder. In the defaults question no row says `in use` when a folder's model leads the session.
- **What fits.** Fit assertions that are not about the path draw a fixed short path, and the rig's checks of the path line follow its wrapping, so neither depends on how long the temporary directory's name is. **The tallest question short rules can make, with a not-offered reason under row 1, takes 25 rows at 80 columns and does not fit 80 by 24.** That is accepted: it asks for a taller window and takes no answer, as any question taller than its window does. Test: `the_tallest_rules_question_with_a_reason_under_row_1_needs_a_taller_window`.
- **Known limits, not fixed.**
  - Between the answer's check and the store's write a folder can still be swapped; the store then records only a path that resolves to itself, so the record is for the path on screen or for nothing.
  - A swap that lands after the answer's check of the path grants nothing where the path then leads: the grant names the drawn path. What the launch reads afterwards it reads through its own path, as any launch does when a folder changes under it.
  - Exact commands beyond five are behind the count line (spec line 42, open for the owner).

### Verifying 1c-2

As 1b-4, and `cargo test --locked -p fusor-config --test trust`.

### Out of scope for 1c-2

A policy rule that keeps a tool call from writing `trust.json` or `trust.lock`: the spec's open question 1. Instruction files in the record. Anything about a folder trusted by `fusor trust`.

### How the reviewer checks 1c-2

- The comparison is one function, `new_rules`, called by the launch check, the change question, the guard and `--list`.
- `-p` never writes `trust.json`: `unattended` has no call of `remember` or `narrow`.
- The launch check calls `folder_rules` once, and row 1 of each question is given rules a question drew.
- No row is marked in the change question, and in the first question when there is a rule.
- `row_one_refusal` is the only place the owner and mode rule lives ("Needs the owner", item 4).
- A `dirs` entry is looked up first and ends the lookup: 1a's pin passes, and no path from `Lookup::Tree` reaches `new_rules`.
- No launch gives a remembered folder `store.view()`.
- With the shim on `PATH`, git runs only after an answer that trusts.

## Part 2a-1: keys before models, the shared key step, the two notes

**Lane A. Base:** `main`. Tasks 22 and 23 depend on nothing and are built first. Task 21 changes the models block of `launch.rs` and is built last, on `main` after 1a ("Where the lanes meet").

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/launch_plan.rs` (new) | `Plan`, `Cannot`, `plan`. 6 tests. |
| `crates/fusor-code/src/main.rs` | `mod launch_plan;`. |
| `crates/fusor-code/src/headless.rs` | `ModelError::NoSidekick`'s text (`92` to `96`). |
| `crates/fusor-code/src/launch.rs` | `-p` uses `plan` (`352` to `363`); the prices load moves up (`446` to `449`); the two notes (`670` to `672`). |
| `crates/fusor-code/src/setup.rs` | The key loop (`183` to `260`) becomes `key_step`. |
| `crates/fusor-git/src/runner.rs`, `user_repo.rs` | `GitError::NotAWorkTree` and `GitError::NoCommits` (D19). |
| `crates/fusor-provider/src/pairing.rs` | `pairings(available) -> Vec<Pairing>`: every pair the keys can run, `default_pairing`'s first. |
| `crates/fusor-tui/src/lib.rs` | `TuiLaunch.delegation_off: Option<String>`, after `cache_note`. |
| `crates/fusor-tui/src/commands.rs` | `/status` adds the reason after `delegation: off` (`485` to `488`). |
| `crates/fusor-code/src/tui_cmd.rs` | The `TuiLaunch` literal fills `delegation_off` from `launch.delegation`, after `cache_note`. |
| Tests | `crates/fusor-code/tests/{headless,delegation,setup}.rs`, `crates/fusor-provider/tests/pairing.rs`, `crates/fusor-tui/src/{tests.rs,panel/tests.rs,commands/tests.rs}`. |
| `docs/headless.md`, `CHANGELOG.md` | The new texts. |

### Task 21: `-p` checks keys first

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

In this part only `-p` calls `plan`. The chat keeps today's call of `choose_models` and today's texts. 2a-2 moves it to `plan`.

**Failing tests first:**

- `no_key_is_reported_as_no_key_even_when_a_lead_is_named` (`headless.rs` tests): `~/.claude/settings.json` holds `"model": "fable"`, no key: exit 2 with the no-key text. Today it is the sidekick text.
- `print_mode_keeps_exit_2_for_a_named_lead_with_no_sidekick`: the whole new sentence. The existing `p_named_lead_without_a_sidekick_asks_for_sidekick_model` passes unchanged.
- In `launch_plan.rs`: `no_key_comes_before_every_model_check`, `a_lead_that_can_run_with_no_sidekick_is_lead_alone`, `a_saved_lead_without_its_key_cannot_run`, `a_saved_sidekick_without_its_key_cannot_run`, `an_openai_key_alone_with_nothing_named_gives_no_fusion`, `a_session_that_cannot_delegate_checks_no_sidekick`.
- `pairings_lists_every_pair_the_keys_can_run_and_the_default_first` (`crates/fusor-provider/tests/pairing.rs`).

### Task 22: the key step, shared

```rust
/// Finds or asks for each provider's key and tests it, as `fusor setup` always has.
/// `only` limits it to one provider. Typed keys that pass are stored.
pub(crate) fn key_step(io: &mut dyn KeyIo, env: &BTreeMap<String, String>, stored: &Keys, only: Option<ProviderId>, …) -> KeyOutcome;
```

`setup::run` calls it and prints what it printed before, byte for byte. The asking (`ask`, `setup.rs:67`) and the test of a key (`163` to `179`) go behind `KeyIo`, so a unit test passes scripted answers and makes no request. `KeyOutcome` says, for each provider, which of four things happened: a usable key, no key given, a typed key refused, or a provider that could not be reached. Setup does not need the last two yet; 2a-2 does.

**Failing tests first:**

- `the_key_step_asks_in_setups_order_and_stores_only_typed_keys` (`setup.rs` tests): scripted answers; the three prompts in order; an environment key is not stored.
- `the_key_step_for_one_provider_asks_once`.
- All eleven tests of `crates/fusor-code/tests/setup.rs` pass unchanged. They are the pin.

### Task 23: the two notes

`UserRepo::discover` returns the two new variants. Their text is today's, so `fusor.delegation` does not change (D20).

- **`NotAWorkTree` is returned only when the project root holds no `.git`.** Today every failure of the first `rev-parse` gives one refusal (`user_repo.rs:82` to `87`), and that includes git's "dubious ownership" stop and a damaged repository. Telling a person inside a real repository to run `git init` would be wrong. So when the root holds a `.git`, the refusal stays `GitError::Refused` with today's sentence and git's error.
- **`NoCommits`** replaces the refusal at `117` to `120`.

Launch prints, in both modes, in place of the generic line:

```
fusor: not a git repository, so the lead works alone (no sidekick). git init and a first commit turn delegation on.
fusor: this repository has no commits yet, so the lead works alone (no sidekick). Make a first commit to turn delegation on.
```

Every other reason keeps `fusor: delegation off: <reason>`, with the reason shown safely (correction 9). `/status` says `delegation: off (not a git repository)`, `(no commits yet)`, `(--no-delegate)`, or the reason. 1b-3 adds `(this folder's files are not loaded)`.

**Failing tests first:**

- `outside_git_the_note_is_one_line` (`delegation.rs`): the first line, once, and no `rev-parse` in stderr. `p_in_non_git_dir_runs_without_delegation` (`533`) changes one assertion: the line it counts. Its JSON checks stay.
- `a_repository_with_no_commit_says_how_to_turn_delegation_on` (`delegation.rs`).
- `a_repository_git_refuses_keeps_the_delegation_off_line` (`delegation.rs`): a repository whose `.git/HEAD` was removed, in a temporary directory with no repository above it. `rev-parse` fails in a root that holds `.git`. Stderr holds `fusor: delegation off:` and git's reason, and does not hold `git init`.
- `every_other_reason_keeps_its_line`: the autocrlf test (`551`) passes unchanged.
- `status_says_why_delegation_is_off` (`commands/tests.rs`, directly after `status_shows_the_profile_and_level`).

### Verifying 2a-1

```
cargo test --locked -p fusor-code --test headless
cargo test --locked -p fusor-code --test delegation
cargo test --locked -p fusor-code --test setup
cargo test --locked -p fusor-code --bin fusor
cargo test --locked -p fusor-provider --test pairing
cargo test --locked -p fusor-git
cargo test --locked -p fusor-tui --lib
cargo clippy --locked --workspace --all-targets -- -D warnings
```

### Out of scope for 2a-1

Any question. The harness-copy line. `NoPairing`'s texts. Anything in `first_run.rs`, `trust_cmd.rs` or the trust block of `launch.rs`: those are lane B's.

### How the reviewer checks 2a-1

- Every `-p` stop keeps its exit code: read the table against the three pins and the existing tests.
- `fusor setup`'s output is unchanged: its tests were not edited.
- `git grep -n 'GitError::Refused' crates` shows no place that should now match a new variant.
- In `launch.rs` the diff is in three places and no other: the models block, the prices load, and the delegation-off line.

## Part 2a-2: the key step, the lead alone and the launch question at launch

**Lane A. Base:** `main` after 2a-1 and 1b-1. If 1b-1 has not merged, this part waits ("Where the lanes meet").

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/launch_plan.rs` | `launch_question`; `settle`, the loop that turns a `Plan` into models; `Answered`. 13 tests. |
| `crates/fusor-code/src/prechat.rs` | The field `models`, last. |
| `crates/fusor-code/src/setup.rs` | `key_step` takes `again: bool`. |
| `crates/fusor-code/src/launch.rs` | In the models block the chat calls `plan` and then `settle`, where it calls `choose_models` today. The keys and the scanner (`331`) become rebindable and are read again after a key is stored. Under the rig: `plan` skips its key checks only when `FUSOR_RIG_SKIP_KEYS` is set, and a typed key that starts `sk-ant-test` passes its test with no request. Both are read only in a build with the `test-rig` feature and debug assertions. |
| `crates/fusor-tui/src/lib.rs`, `models.rs` | `model_name` and `sent_to` are exported (`models.rs:88`, `119` become `pub`). |
| `crates/fusor-tui/tests/terminal.rs` | `Rig::launch` sets `FUSOR_RIG_SKIP_KEYS=1`, so every existing test, which has no key, starts as before. `Rig::bare` does not set it. |
| `crates/fusor-tui/tests/terminal/models.rs` | 4 tests. |
| `docs/setup.md`, `CHANGELOG.md` | The first run with no key. |

### Task 24: no key, and the lead alone

In the chat, where `-p` exits:

- **`NoKey`:** print

```
Fusor needs a key from a model provider. None was found in the environment
or in ~/.fusor/credentials.json. An Anthropic key alone is enough to start.
Keys you type are saved to ~/.fusor/credentials.json, readable only by you.
```

  then `key_step`, with setup's prompts and hidden input, and `again: true`.
- **`LeadAlone`:** the session starts with no sidekick and delegation off, and says `fusor: no sidekick can run with the keys present, so the lead works alone. fusor setup adds a key.`

**The key step at launch differs from setup's in five ways.** `fusor setup` itself does not change.

1. **A typed key that its provider refuses is asked for again,** until the person presses Enter alone. Setup's loop prints `…run fusor setup again` and moves to the next provider (`setup.rs:214` to `236`); at a launch that would end the launch over one typo. With `again: true` the step prints setup's refusal line and then the same prompt.
2. **A provider that could not be reached is not asked again.** A test that got no answer says nothing about the key (`setup.rs:226` to `231`). The key is not stored, the step says setup's `could not be checked` line, and it goes on to the next provider.
3. **The last line says what happened.** With a usable key the launch goes on. With none, exit 2 and one of:

```
No key entered, so Fusor did not start. Run fusor again when you have one.
The key was refused, so Fusor did not start. Nothing was saved. Check the key and run fusor again.
The key could not be tested because its provider could not be reached, so Fusor did not start. Nothing was saved. Run fusor again when the network is back.
```

   The first is for a person who gave no key. The third is used when any typed key met a provider that could not be reached; else the second, when any was refused.
4. **The key that is stored is the string that was tested.** It is held in memory between the two, and `credentials::store` (`credentials.rs:104`) adds it to the file as that file is when it writes.
5. **After a key is stored, the launch reads the keys again with `keys_and_scanner`** (`launch.rs:205`, called at `331`), so the scanner built with them (`331`) knows the new key as a secret. Then `plan` runs again.

**Signals and the hidden prompt.** The key step runs inside `Prechat::cooked` ("The pre-chat seam"), on a blocking thread, in cooked mode, after `ask` has left raw mode. So:

- Typed-ahead input is thrown away before the first prompt. A second Enter pressed after the trust answer does not skip the Anthropic prompt.
- Ctrl+C at `Anthropic API key (Enter to skip):`, during a key's test over the network, or between prompts, is caught by the one listener. Echo is put back, and the launch exits 130. Without it, the first Ctrl+C after a trust question would do nothing, and one with no earlier question would kill the process with echo off.

**Failing tests first,** in `launch_plan.rs`, with a scripted `KeyIo` and a scripted answer source in place of the terminal:

- `with_no_key_the_key_step_runs_and_the_launch_goes_on`: the keys are read again, and the scanner knows the new key.
- `declining_every_key_exits_2_with_one_line`: the first last line.
- `a_refused_key_is_asked_for_again`: a key the scripted provider refuses, then one it takes, at the same prompt: the launch goes on, and only the second is stored. Then: a refused key and Enter at every prompt: exit 2 with the second last line, and nothing stored.
- `an_unreachable_provider_says_so_and_saves_nothing`: the scripted test gets no answer: the prompt is not repeated, exit 2 with the third last line, and no credentials file is made.
- `a_named_lead_with_no_sidekick_starts_alone_and_says_so`: an OpenAI key and `--model openai:gpt-6-luna` in a repository with a commit: no sidekick, the line, delegation off with the reason `no sidekick can run with the keys present`.
- `setup_never_asks_again`: `key_step` with `again: false` and a refused key asks once, as today.

In `crates/fusor-tui/tests/terminal/models.rs`, through `Rig::bare` with `--trust` and no key variable:

- `a_bare_fusor_with_no_key_asks_for_one_then_opens_the_chat_on_a_real_terminal`: the three lines; a key typed at the first prompt, Enter at the other two; the chat reaches `ready (`; `credentials.json` is mode 0600 and holds the key; the key is in no output.
- `ctrl_c_at_the_key_prompt_restores_the_terminal_and_exits_130`: at `Anthropic API key (Enter to skip):` the test writes byte 3. Exit 130. The terminal echoes again (`assert_restored`, and a line typed at the shell after it is shown).

### Task 25: the launch question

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
- **The key row** runs `key_step` for one provider (D22), inside `Prechat::cooked`, then reads the keys again and runs `plan` again. It is left out when the cause is not a key.
- **Quit,** Esc and Ctrl+C: exit 2.
- Names are `fusor_tui::model_name`; the place is `fusor_tui::sent_to`; rates are the price table's (D23). Nothing in it comes from the folder.
- **The models that run are the row's.** Each row holds the model references it was built from, and the answer uses those. Nothing is worked out again between the answer and the session. The rates shown come from the price table this launch loaded once, the same value that prices the session.
- The question is asked through `Prechat::ask`. The answer is kept in `Prechat.models` for the process (D21), so `/clear` does not ask again.

**Failing tests first,** in `launch_plan.rs`:

- `a_saved_lead_without_its_key_asks_and_never_switches_by_itself`: the whole text; a scripted Quit gives exit 2 and no models.
- `a_saved_sidekick_without_its_key_asks`: two rows that run something.
- `an_openai_key_alone_asks_before_luna_leads_alone`.
- `the_launch_question_shows_list_rates_and_marks_no_row`: the rates are the test's own price table's, and `marked` is `None`.
- `a_model_from_the_claude_settings_file_is_named_as_such`.
- `a_lead_with_no_price_row_offers_no_key_row`.
- `the_key_row_asks_for_one_key_and_plans_again`.

In `crates/fusor-tui/tests/terminal/models.rs`, each with `--trust` and `FUSOR_RIG_ASK_PAUSE_MS=0`, waiting on the screen and never on a fixed time:

- `a_saved_lead_without_its_key_asks_on_a_real_terminal`: `lead.model` is `openai:gpt-6-luna`, an Anthropic key. The question; `1`, a wait for the mark, then Enter; the chat opens on Opus 5.5.
- `enter_alone_at_the_launch_question_does_nothing`: Enter, then `1` and a wait for the mark: the question was still up. Ctrl+C: exit 2.

### Verifying 2a-2

```
cargo test --locked -p fusor-code --bin fusor launch_plan
cargo test --locked -p fusor-code --test setup
cargo test --locked -p fusor-code --test headless
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
```

The last command needs a pty; a builder who cannot open one says so, and the integrator runs it.

### Out of scope for 2a-2

Saving anything. ChatGPT sign-in: when its step 5 lands, the key step and this question inherit `Continue with ChatGPT` from setup. Anything about trust: the rig tests pass `--trust`.

### How the reviewer checks 2a-2

- Nothing switches without a choice: every `Plan` but `Run` and `LeadAlone` ends in a question or an exit.
- The key step and the question read the environment and `~/.fusor` only.
- A typed key is never printed, and the rig's shortcut for testing a key is under the `test-rig` feature.
- After a key is stored, the scanner is rebuilt: the new key is a known secret before any prompt is checked.
- `-p` is as after 2a-1, and `fusor setup` is as before: `headless.rs` and `setup.rs` tests were not edited.

## Part 2b: the shared writer and the defaults question

**Lane A. Base:** `main` after 2a-2. Task 26 needs no reader, so it can be built while 2a-2 waits for 1b-1.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-code/src/defaults.rs` (new) | `write_pairing`, `defaults_question`, `destination_question`, `ask_defaults`. 14 tests. |
| `crates/fusor-code/src/setup.rs` | `write_pairing` (`341` to `372`) and its two tests (`381`, `409`) move out; setup calls the new one. |
| `crates/fusor-code/src/launch_plan.rs`, `launch.rs` | The question after the models are known, in the models block; a pick replaces the session's models. |
| `crates/fusor-code/src/main.rs` | `mod defaults;`. |
| `crates/fusor-tui/tests/terminal/models.rs` | 1 test, and the release unit's check if 1c-2 has merged. |
| `docs/setup.md`, `README.md`, `CHANGELOG.md` | The first run. |

### Task 26: the one writer

`write_models(fusor_dir, lead, sidekick) -> Result<(), NotSaved>` is the only code that writes `~/.fusor/settings.json`. Each role is optional: a role given `None` is left byte for byte as stored. `write_pairing` is the same call with both roles, for the defaults question.

- **What it writes:** `lead.model` and `sidekick.model`, each a full `provider:model` reference.
- **The merge:** every other key in the file is kept, in the file's order. A `lead` or `sidekick` that is to be written and is present and not an object is refused and named (as built, after the review: `main` replaced it): the file is left whole and the error is `NotSaved::KeyNotAnObject`.
- **The directory:** made with mode 0700 when missing.
- **The mode:** a new file gets 0600. An existing file keeps its mode.
- **The write:** `credentials::write_whole` (`credentials.rs:144`): a temporary file beside the target, synced, renamed over it.
- **A link:** a linked file is resolved and the write replaces the file the link names, whatever file that is, as today (`setup.rs:345`) and as the spec says (R4). A link that names no file is replaced by a new file, as today.
- **Never:** a file in the folder, or `~/.claude/settings.json`, unless the person's own link names it.
- **The read:** the writer reads the file when it writes. It is never given the settings the launch loaded, which can be minutes old after a question. It takes no lock, for the reason in "One read for a check and its use": the later of two answers stands, and no other key is lost between two Fusor writers.
- **When it cannot write:** the file is left as it was. A file that is not a JSON object gives `NotSaved::NotAnObject`; a `lead` or `sidekick` that is not an object gives `NotSaved::KeyNotAnObject` with its name (`Not saved: lead in ~/.fusor/settings.json is not an object. Fix or remove it, and Fusor will ask again next time.`); any other failure gives `NotSaved::Io`. The choice still applies to this session.
- **`fusor setup` and saved models (as built, after the review; the spec's owner line 37):** setup keeps a saved `lead.model` and `sidekick.model` that can run (a working key, a price row, a provider in this build), exactly as stored, and writes only a role it changes. It checks a kept model against its provider's model list as it checks the recommended pair: retired or not offered is said, nothing is written, exit 1. A key whose check got no answer is unknown: a saved model at that provider is kept and said to be unchecked. A role with no saved model is filled with the recommended one. A saved model that cannot run is replaced and said when the recommended one goes to the same destination; where it goes elsewhere interactive setup asks one yes/no question, default No, and `--non-interactive`, or a No, keeps the saved model, says the reason and the fix, writes nothing and exits 1.

**Failing tests first,** in `defaults.rs`:

- `a_new_settings_file_is_0600_and_an_existing_one_keeps_its_mode`.
- `the_writer_keeps_other_keys_and_writes_through_a_link`: the moved link test, plus a second key kept.
- `the_writer_leaves_a_file_that_is_not_an_object`: `[]` and `{not json`: the bytes are unchanged and the error is `NotAnObject`.
- `the_writer_leaves_a_file_whose_lead_or_sidekick_is_not_an_object` and `a_role_that_is_not_written_is_left_as_stored` (added after the review).
- `a_dangling_link_is_replaced_by_a_new_file` (added after the review).
- `the_writer_makes_the_directory_0700`.
- `the_writer_replaces_the_file_whole_and_leaves_no_temporary_file`: the moved test.
- `setup_writes_pairing_and_credentials_0600` (`crates/fusor-code/tests/setup.rs:128`) passes unchanged: the mode it checks is the credentials file's. No test pins 0644 for the settings file.

### Task 27: the defaults question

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
- **The pair saved is the pair the row showed.** `write_pairing` gets the two model references the chosen row holds, and the second question's `sends code to` line is built from the same row. Nothing is worked out again after the answer.
- **Not now** and Esc: `No default saved. Fusor will ask again next time.`
- **Ctrl+C:** the terminal is restored, nothing is saved, exit 130.
- The questions are asked through `Prechat::ask`.
- **Not saved:** `Not saved: ~/.fusor/settings.json is not a JSON object. Fix it, and Fusor will ask again next time.` (or D27). The session uses the pick.
- **A session that cannot delegate** is still asked, and says its lead-alone line after.
- **Never asked** in `-p`, with no terminal, with `TERM` unset, empty or `dumb`, after the first chat of a launch, or when the keys can run no pair. A session without the folder's files is asked as any other.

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

In `crates/fusor-tui/tests/terminal/models.rs`:

- `a_launch_with_no_default_asks_and_enter_saves_both_models_on_a_real_terminal`: a folder trusted by `fusor trust`, one Anthropic key, `FUSOR_RIG_ASK_PAUSE_MS=0`. One Enter. The saved line; `settings.json` holds both models and keeps `launchBanner`; its mode is unchanged; the chat opens. A second launch asks nothing.
- `two_enters_start_a_fresh_repository_and_neither_is_asked_again`: the release unit's promise, added here only if 1c-2 has merged; if not, 1c-2 adds it. A fresh repository, one key, nothing saved: Enter at the trust question, Enter at the defaults question, the chat. A second launch reaches `ready (` with no question.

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

The first-run screen (the spec's step 5). `/model save`, `fusions` and `--fusion`. Setup's wording where nothing is saved.

### How the reviewer checks 2b

- `git grep -n 'settings.json' crates/fusor-code/src` shows one writer.
- The writer's target is under the Fusor home only.
- The rows are built from the keys, the price table and `pairings`. `defaults_question` takes no settings value that a folder's file can set.
- A new destination's question cannot be skipped: there is no path from Enter on such a row to `write_pairing` but through it.
- `write_pairing` takes model references from a row and reads the file itself: no caller passes it settings loaded earlier.
- `fusor setup` prints what it printed where no model is saved: the tests it had were not edited. With a model saved it follows the rule in Task 26.

## Safety checks the reviewer can run on the whole unit

1. **Nothing from the folder is printed in a question but its path and its rules, made safe.** In a folder whose name, branch, `CLAUDE.md`, `model` and `env` entry each hold a marker word and an escape sequence, run `fusor` in a pty and search the raw output: the markers of the branch, the file, the model and the `env` entry are absent, and no escape from the folder is present.
2. **No git command and no settings load before the answer.** Put a `git` that writes a marker first on `PATH`. The marker is absent while the first question is up, and absent after "No".
3. **A folder cannot pre-seed the trust file or answer a question.** A folder that holds its own `trust.json`, `.fusor/trust.json` and a `settings.json` with every trust-like key is still asked. `grep -rn 'trust.json' crates/*/src` shows the file opened only under the Fusor home. A settings file that is a FIFO does not hang the launch.
4. **A hostile folder's settings cannot pick a model, a provider or a looser mode.** With the fixture trusted and each value of the spec's table as its `model`, `lead.model` and `sidekick.model`, the request goes where the person's own settings send it. With `plan` in the person's own file and each of the four modes in the folder's, the session is never looser than `plan`.
5. **No answer without a person.** Pipe `1\n`, a paste and a burst at the question: none answers. `-p` and a launch with no terminal never show it.
6. **Trust does not grow.** A clone made below a remembered folder asks. A rule added to a remembered folder asks, whether a checkout added it or another repository was put at the path; it is exit 3 in `-p`. The one thing not caught is another repository at a remembered path with no new rule (R2).
7. **A script that ran `fusor trust` once still runs.** 1a's pin passes on the finished unit: the folder cloned again at its path, and the folder with a new allow rule, both run in `-p`.
8. **Ctrl+C always gets the terminal back.** At a question, at the hidden key prompt, and in the wait before the chat: the terminal echoes afterwards.
9. **A check and its use read once.** Replace a folder's `.claude/settings.json` with a FIFO in a loop while `fusor` starts: no launch hangs. Add and remove an allow rule in a loop while a session rebuilds its policy: the rule is never in a decision's log as `allow`. Run `fusor trust --forget X` and `fusor trust Y` together in a loop: X never comes back.
10. **`crates/fusor-policy` is untouched:** `git diff --stat 4a5acc0 -- crates/fusor-policy` is empty.

## Parked work, and the order it merges in

**Steps 1 and 2 merge first.** The parked work rebases over them. The table of the two lanes is at the top; this one is for work outside this plan.

| File | These parts | Parked work | What the later one must keep |
| --- | --- | --- | --- |
| `crates/fusor-code/src/launch.rs` | 1a, 1b-1 to 1b-4, 2a-1, 2a-2, 2b | Sign-in 4d (`Launch.openai_key`, `key_provider`); picker 3a, 3b, 3f, 3k | The `Asker` in the four signatures; the trust decision at the top of `prepare_resuming`; `plan` before the models |
| `crates/fusor-code/src/headless.rs` | 1a, 1b-1, 1b-3, 1b-4, 1c-1, 2a-1 | Sign-in 4d (`drive`), step 5; picker 3f (`drive`) | `LoadOptions`' two fields; `choose_models`' folder rule |
| `crates/fusor-code/src/tui_cmd.rs` | 1b-1, 1b-2, 1b-3, 2a-1 | Sign-in 4d (`summary`), 4f (`plan_hooks` in the `TuiLaunch` literal); picker 3f | Every field added to the same literal (`238` to `270`) |
| `crates/fusor-code/src/setup.rs` | 2a-1 (`key_step`), 2a-2, 2b (the writer leaves) | Sign-in step 5 (`Continue with ChatGPT`) | Step 5 adds its offer inside `key_step`, so launch inherits it |
| `crates/fusor-provider/src/pairing.rs` | 2a-1 (`pairings`) | Sign-in step 5; picker 3a (`Fusion`, `FUSIONS`) | After 3a, `pairings` reads the table of fusions, and 2b's question gains its rows |
| `crates/fusor-provider/tests/pairing.rs` | 2a-1, one test | Picker 3a, three tests | Both add tests |
| `crates/fusor-tui/src/lib.rs` | 1b-1, 1b-2, 1b-4, 2a-1, 2a-2 | Sign-in 4f (`plan_prompt`, `TuiLaunch.plan_hooks`) | Every field of `TuiLaunch`; every arm of the loop |
| `crates/fusor-tui/src/commands.rs` | 1b-2, 2a-1 (`status`) | Sign-in 4f; picker 3f to 3j (`status`, `Controls`) | The trust line and the delegation reason in `status` |
| `crates/fusor-tui/src/models.rs` | 2a-2, two functions made public | Picker 3f to 3k | The two exports |
| `crates/fusor-tui/src/{tests.rs,panel/tests.rs}` | 1b-2, 2a-1, the `TuiLaunch` literals | Sign-in 4f, the same literals | Every field |
| `crates/fusor-tui/tests/terminal.rs` | 1b-1, 2a-2; the lanes' tests are in `tests/terminal/` | Picker 3k, one test | `Rig::bare` beside `Rig::launch`, and the two `mod` lines |
| `crates/fusor-protocol/src/journal.rs` | 1b-3, one entry | Sign-in 4c is merged; 4f adds entries | `has_supervisor_records` and `journal_entry` must name every new entry |
| `CHANGELOG.md` | Most parts | All | Entries under `[Unreleased]` |

- **Sign-in step 4, parts 4d to 4g,** edit `launch.rs`, `headless.rs` and `tui_cmd.rs` in other functions than these parts do, but in the same files. They rebase over the last of the ten.
- **Sign-in step 5** changes what "no key" means: a sign-in counts as OpenAI access. It rebases over 2b and changes `plan`'s first check and `key_step`.
- **The picker's step 3** rebases over 2b. Its part 3a then feeds `pairings`. The spec's step 5 (the first-run screen) waits for its part 3j and is not in this plan.
- **Live-pairing step 4** loses the two model refusals to 1a and the writer to 2b.

## Out of scope for every part

- The spec's steps 3 to 6: the three two-row questions, the no-terminal text, `-p` landing as hold, `FUSOR.md`, the first-run screen, a folder's `AGENTS.md`.
- Memory.
- Any change to `crates/fusor-policy`, and any new protection for `~/.fusor`.
- The escaping of instruction paths and bodies in the system prompt (the spec's step 4). Only the working directory in the first message is escaped here (Task 9).
- Any change to what `fusor trust DIR` writes or means.
- A version bump, a tag or a release.

## Noted, not fixed

- **A bare tool-name rule with a `*` past column 80** is drawn cut with no wildcard note. It is harmless: a bare name is in the tier that is always drawn.
- **`breadth()` classes a tool-name wildcard that also has a pattern** (`mcp__srv__*(x)`) as exact, so it can sit behind the count line. MCP is not supported today.
- **A key pressed before the question was read** can count after the pause, when the reader was starved or the line is slow (D4).
- **Another repository put at a remembered path** is asked about only if its settings have a rule that was not accepted. With no new rule its instruction files load with no question (R2).
- **Between 1b-2 and 1b-4,** session trust is `--trust` as it is today: a rule that a pull adds during the session is applied, and so is one that lands between the question and the load. No release is cut then.
- **An older build** resumes a session that was started without the folder's files as if it had them, when the folder is trusted there: it cannot read the new journal entry and falls back as it does for any journal it cannot read (`launch.rs:701`).
- **A link that is pointed at a stored login credentials file between the refusal and the open.** `StdFs::read` checks the path and its resolved form and then opens the path again (`fs.rs:56` to `73`), and `read_bounded` makes the same refusal before its one open. This is today's code for every file Fusor reads, and this plan does not change it. The lead is told.
- **Two key steps that finish in the same instant** can lose one typed key, and a key that another process changes just after it was stored is used untested. Both are as `fusor setup` is today.
- **`fusor setup` leaves the terminal as it does today** if it is killed while its hidden prompt is up. Only the launch's key step is covered by the listener.
- **The lines a trust question leaves appear twice:** in the scrollback, and as the chat's first notes (D7).
- **A command that a folder's allow rule approves can write `trust.json`.** The spec says so and designs no guard (its open question 1).
