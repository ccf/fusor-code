# ChatGPT sign-in, step 1: record, lock and hygiene

**Spec:** `docs/specs/2026-12-15-chatgpt-sign-in.md`, build order step 1, with sections 3, 4 and 8.
**Base commit:** `8de82c3` on `main`. Every file and line reference below was read at that commit.
**Shape:** one branch, one pull request. Seven tasks, in order. The tree builds and passes after each.
**Size:** about 1,000 to 1,200 changed lines, tests included. `store.rs` is the largest part, at about 700 to 800: a hand parser with a closed schema, six error messages and about twelve tests over five fixtures. It is still one pull request.

> **Execution.** The builder has this plan, the spec and the repository. The builder has no network, cannot commit, and cannot run a test that starts a child process. Each task says which commands the builder runs. The section "Verification" says what is left to the integrator.

## Spec corrections needed

These are places where the spec is wrong about today's code, or leaves a gap, for this step. Each was checked by running the code at the base commit. The plan works as written below; the owner may rule otherwise.

1. **The commit secret names are pinned to the policy crate.** The spec says both token file names "join the secret names" in `fusor-git/src/secret.rs`. That list is `SECRET_NAMES` (`secret.rs:14-23`). A policy test, `toolchain_secrets_cover_spike_17_names` (`crates/fusor-policy/tests/worker.rs:976-997`), asserts that `fusor_policy::is_toolchain_secret` accepts every entry of that list. The policy keeps its own copy, `SPIKE17_SECRET_NAMES` (`crates/fusor-policy/src/worker.rs:194-203`). Adding a name to `SECRET_NAMES` alone makes that test fail (checked: it panics at `worker.rs:980` with `chatgpt-auth.json`). Fixing it there needs a second policy edit, which is outside the limit below. **This plan** leaves `SECRET_NAMES` alone and adds a separate list in `fusor-git` (Task 5). The effect the spec wants is the same: a capture treats both names as secret.
2. **The policy edit alone does not hide the token file from a search.** The spec names only `FUSOR_SECRET_FILES` for the file tools. The search walk in `fusor-tools` checks an entry below its root with `child_is_secret` (`crates/fusor-tools/src/walk.rs:204-231`). That function asks the policy about Fusor's own directory only when the entry is named `trust.json` (`walk.rs:212-213`). So a Grep or Glob whose root is Fusor's directory, or a directory above it, would still list and open `chatgpt-auth.json` after the policy edit (checked: with the name added to `FUSOR_SECRET_FILES`, the walk's unit test still yields `fusor/chatgpt-auth.json`). **This plan** adds `crates/fusor-tools/src/walk.rs` to the step's files and widens that one name check to a short list (Task 7). The spec's file list for step 1 should gain that file.
3. **The host identifier needs random bytes, and step 1 has no source of them.** The spec gives step 1 "no new dependency" and a test named for the host identifier. `fusor-code` depends on no random source today (`crates/fusor-code/Cargo.toml`); the workspace's `uuid` has only the `v7` feature (`Cargo.toml`, `[workspace.dependencies]`), and `getrandom` joins `fusor-code` in step 2. **This plan** gives step 1 the file's name and path only. Step 2 creates the file. The step 1 test plants a host identifier file and proves that sign-out and forget leave it alone.
4. **`write_whole` has three other callers.** The spec says `write_whole` "takes that name as a parameter". Today it derives the temporary name itself (`credentials.rs:144-162`) and is called for the credentials file (`credentials.rs:121`, `137`), the update check (`update.rs:113`) and the settings file (`setup.rs:370`). **This plan** adds a second function that takes the name and makes `write_whole` call it, so the three other files are written exactly as today (Task 1).
5. **`learn(value)` has no name for the marker.** The scanner replaces a hit with `[redacted: <kind>]`, and a known value's kind is its name (`fusor-secrets/src/lib.rs:12-13`). **This plan** makes the method `learn(name, value)`.
6. **The module needs a file the spec does not list.** `crates/fusor-code/src/chatgpt/mod.rs` must exist to hold `store.rs`.

A leak found on the way, fixed in this step by the owner's ruling: `credentials.json.bad` is in `FUSOR_SECRET_FILES` but has no secret name, so the same search walk lists it today (checked with the same unit test). The file can hold a working provider key. Task 7 adds it to the walk's list in `crates/fusor-tools` and plants it in both tests. The policy crate needs no change for it.

## Goal

Give later steps a safe place to keep the sign-in. After this step the repository has:

- the record file's reader and writer, with its lock, in a module nothing calls yet;
- a secret scanner that can learn a token while streams are open;
- both token file names treated as secret by the policy, the search walk and the commit capture.

Nothing a person can reach changes. No command, flag, setting or output changes.

## The limit on the policy crate

`crates/fusor-policy` is frozen. The owner approved one edit on 2026-12-15: adding the two sign-in token file names as secret files. This step's whole change to that crate is one constant and its comment, plus one added test:

- in `crates/fusor-policy/src/paths.rs`, the constant `FUSOR_SECRET_FILES` (line 29) gains `"chatgpt-auth.json"` and `"chatgpt-auth.json.tmp"`, and its doc comment (lines 27-28) names them;
- in `crates/fusor-policy/tests/evaluate.rs`, one new test function. No existing test changes.

The builder must touch nothing else in `crates/fusor-policy`: no other constant, no function, no other file. In particular `SPIKE17_SECRET_NAMES` in `src/worker.rs` and `secret_name_in` in `src/paths.rs` stay as they are. If a task seems to need another policy edit, the builder stops and reports it.

## Files

| File | Change |
|---|---|
| `crates/fusor-code/src/credentials.rs` | Add `write_whole_via`; `write_whole` calls it. |
| `crates/fusor-code/src/chatgpt/mod.rs` | New. Declares `store`. |
| `crates/fusor-code/src/chatgpt/store.rs` | New. The record, its errors, the lock, load, write, sign-out, forget. |
| `crates/fusor-code/src/main.rs` | One `mod chatgpt;` line with a dead-code allowance. |
| `crates/fusor-secrets/src/lib.rs` | `Scanner::learn`; the known set and the start table move behind one shared lock. |
| `crates/fusor-secrets/src/stream.rs` | The look-back is read per chunk. |
| `crates/fusor-secrets/tests/stream.rs` | One new test. |
| `crates/fusor-git/src/secret.rs` | A new list of the two token file names, read by `secret_file_name`. One new unit test. |
| `crates/fusor-policy/src/paths.rs` | `FUSOR_SECRET_FILES` gains two names. See the limit above. |
| `crates/fusor-policy/tests/evaluate.rs` | One new test. |
| `crates/fusor-tools/src/walk.rs` | The name check in `child_is_secret` covers the two names and `credentials.json.bad`. The unit test plants all three. |
| `crates/fusor-tools/tests/files.rs` | One new test. |

No `Cargo.toml` and no `Cargo.lock` change. No changelog entry: nothing a person can reach changes.

## Decisions the spec leaves open

- **D1. Parse by hand.** `store.rs` reads and writes the record through `serde_json::Value`, as `credentials.rs:82-98` and `129-139` do. Reason: `fusor-code` has no `serde` dependency and the step adds none.
- **D2. Times.** The three token times are `fusor_protocol::Timestamp`, read with its `FromStr` (`crates/fusor-protocol/src/timestamp.rs:330`) and written with `rfc3339_seconds()` (`timestamp.rs:70`). `rfc3339_seconds()` drops the fraction, so a written time is cut to the whole second and does not equal a time with a fraction when read back. Test fixtures use whole-second times. Reason: the type exists and round-trips at whole seconds.
- **D3. A closed schema.** An unknown top-level key, or an unknown key inside `account` or `tokens`, makes the record damaged. Reason: the file is rewritten whole, so an unknown key would be dropped silently.
- **D4. Order of the checks.** Mode first, before any read. Then JSON. Then `version`: more than 1 is "newer", checked before any other field. Then `issuer`. Then the fields. Reason: a newer file's fields may differ, and an exposed file should not be parsed.
- **D5. What sign-out changes.** It sets `tokens` to null and `state` to `signed_out`. It keeps `account`, `clients`, `pending_client`, `plan_usage` and `notice_shown`. With no record it writes nothing. A `none` record stays `none`. Reason: the spec keeps client IDs and re-authorises the last account; `none` means "never held tokens".
- **D6. What forget deletes.** The record and a stray temporary file. It keeps `host-id` and the lock file. Reason: the spec creates the host identifier once, and the lock file holds nothing.
- **D7. The lock.** A loop of `try_lock` with a 50 ms sleep, up to the wait. The functions are blocking. Reason: the standard library's blocking lock has no timeout; step 2 calls these from a blocking task.
- **D8. A lock timeout is "transient" by a method.** `StoreError::is_transient()` is true only for the timeout. Reason: no shared error type has a transient class yet (`ErrorClass`, `crates/fusor-protocol/src/event.rs:32-42`); step 3 maps it.
- **D9. The directory.** Taking the lock creates Fusor's directory when missing, with mode 0700 and its parents, as `create_private_dir_all` does in `crates/fusor-store/src/lib.rs:573-575`. A plain load of a missing directory returns "no record". Reason: the lock is the first thing every writer takes.
- **D10. Dead code.** `mod chatgpt;` carries `#[allow(dead_code)]` with a comment that step 5 removes it. Reason: `fusor-code` is a binary, nothing calls the module until then, and the hook fails on warnings. An expectation attribute would fail in the test build, where the tests use the code.
- **D11. No `Debug` on secrets.** `Tokens` and `Record` do not implement `Debug`. `State`, `Account`, `Tokens` and `Record` derive `Clone` and `PartialEq`, and nothing else. `StoreError` implements `Debug`, and holds no file content. So a test cannot use `assert_eq!` on a record or its tokens, or `unwrap_err()` on a result that holds one: neither compiles. Tests compare with `assert!(a == b)` or `matches!`, and take an error with `.err().unwrap()`, as `credentials.rs:221` does. Reason: spec section 4.
- **D12. Short learned values are ignored.** `learn` skips a form shorter than `MIN_KNOWN_LEN` (`fusor-secrets/src/lib.rs:32`), as `from_env` does. Reason: one rule for every known value.
- **D13. Where the policy test lives.** The spec's hygiene test goes in the policy's own `tests/evaluate.rs`, beside `fusor_credentials_file_is_secret` (`evaluate.rs:294-338`). Reason: it is the test of the approved edit, and Read and Bash are judged there.

## Tasks

Each task: write the tests first and see them fail, then the code, then run the task's commands. "Fails first" means the test does not compile or does not pass before the code is written.

### Task 1: A whole-file write through a named temporary

**File:** `crates/fusor-code/src/credentials.rs`.

**Builds on:** `write_whole(path, bytes, mode)` at lines 144-162.

**Change.**

- Add `pub(crate) fn write_whole_via(path: &Path, tmp: &Path, bytes: &[u8], mode: u32) -> io::Result<()>`. It holds today's body from line 148 on: remove `tmp`, create it new with `mode`, write, sync, rename over `path`, and remove `tmp` on any error.
- `write_whole` keeps its signature and its name for the temporary (`.{name}.{pid}` beside the file, lines 145-147) and calls `write_whole_via`.
- No caller changes (`credentials.rs:121`, `137`; `update.rs:113`; `setup.rs:370`).

**Tests,** in the file's `tests` module (line 164):

- `a_named_temporary_is_replaced_and_gone_after_the_write`: plant a file at the temporary's path with other bytes. Call `write_whole_via`. Assert the target holds the new bytes with mode 0600, and the temporary no longer exists.
- `a_failed_named_write_leaves_the_old_file_and_no_temporary`: the target path is an existing directory, so the rename fails. Assert an error, the directory still there, and no temporary left.

**Run:** `cargo test --locked -p fusor-code --bin fusor credentials::`. The three existing tests in that module still pass.

### Task 2: The record, its errors and a plain load

**Files:** new `crates/fusor-code/src/chatgpt/mod.rs` and `crates/fusor-code/src/chatgpt/store.rs`; `crates/fusor-code/src/main.rs`.

**Builds on:** the shape of `credentials.rs`: `FILE` and `path` (lines 17-22), the error enum and its `Display` (lines 29-63), the mode check (lines 72-80).

**Change.**

- `main.rs`: after `mod config_cmd;` (line 3), add `mod chatgpt;` with the allowance of D10.
- `chatgpt/mod.rs`: a module comment and `pub(crate) mod store;`.
- `store.rs`, all `pub(crate)`:
  - Constants: `FILE = "chatgpt-auth.json"`, `TMP_FILE = "chatgpt-auth.json.tmp"`, `LOCK_FILE = "chatgpt-auth.lock"`, `HOST_ID_FILE = "host-id"`, `ISSUER = "https://auth.openai.com"`, `VERSION = 1`, `LOCK_WAIT` of 45 seconds. Functions `path`, `tmp_path`, `lock_path`, `host_id_path`, each joining a name to the Fusor directory.
  - `enum State { None, SignedIn, Ended, SignedOut }`, written as `none`, `signed_in`, `ended`, `signed_out`.
  - `State` and the three structs below derive `Clone` and `PartialEq` (D11).
  - `struct Account { sub: String, email: Option<String> }`.
  - `struct Tokens { access_token, refresh_token, scope: String; expires_at, earliest_refresh_at, refresh_issued_at: Timestamp }`. No `Debug`.
  - `struct Record { state, account: Option<Account>, clients: BTreeMap<String, String>, pending_client: Option<String>, plan_usage: bool, notice_shown: bool, tokens: Option<Tokens> }`. No `Debug`. `version` and `issuer` are not fields: they are written from the constants and checked at load.
  - `enum StoreError { Exposed { path, mode }, Newer { path, version }, Damaged { path }, ForeignIssuer { path }, LockTimeout { path, waited }, Io { path, error } }` with `Debug`, `Display` and `is_transient()` (D8).
  - `fn load(fusor_dir) -> Result<Option<Record>, StoreError>`: a plain read. It takes no lock and never looks at the temporary file. A missing file or directory is `Ok(None)`.
  - A private `parse(path, text)` and a private `render(&Record) -> String` that writes every key of the spec's example (section 3), pretty-printed, with a final newline.

**Load rules,** in this order (D4):

1. Group or others have any permission bit (`mode & 0o077 != 0`): `Exposed`. The file is not read.
2. Not a JSON object: `Damaged`.
3. `version` is missing or not a positive integer: `Damaged`. Greater than 1: `Newer`.
4. `issuer` is not exactly `ISSUER`: `ForeignIssuer`. Missing or not a string: `Damaged`.
5. A missing key is `Damaged`. Every key of the spec's example (section 3) must be present: the nine top-level keys (`version`, `issuer`, `state`, `account`, `clients`, `pending_client`, `plan_usage`, `notice_shown`, `tokens`), both keys of `account` when it is an object, and all six keys of `tokens` when it is an object. Nothing is defaulted. Only `account`, `account.email`, `pending_client` and `tokens` may be null.
6. Any other fault is `Damaged`: an unknown key (D3), a wrong type, a value in `clients` that is not a string, an unknown `state`, a time that does not parse, `signed_in` without `tokens` or without `account`, or any other state with `tokens` not null.

**Messages.** Each names the file's real path and ends with its remedy from spec section 8:

- `Exposed`: says the mode and that group or others can read it, then ``run `chmod 600 <path>` ``.
- `Newer`: `upgrade Fusor, or run fusor logout --forget and sign in again`.
- `Damaged` and `ForeignIssuer`: `run fusor logout --forget, then fusor login`. The two differ in their first clause.
- `LockTimeout`: names the lock file and the seconds waited.
- No message ever holds a byte of the file's content.

**Tests,** in `store.rs`'s `tests` module, each in a temporary directory:

- `an_unreadable_record_is_refused_and_names_its_own_remedy` (spec). Four cases: a valid record with mode 0644; text that is not JSON, and a `signed_in` record with `tokens: null`; `version: 2`; `issuer: "https://example.test"`. For each: `load` returns the matching variant; the message holds the remedy above; the message holds neither token planted in the file; the file's bytes and mode are unchanged afterwards.
- `a_record_round_trips_and_an_absent_one_is_none`: `load` on an empty directory, and on a missing directory, is `Ok(None)`. `parse(render(r))` equals `r` for a `signed_in` record and for a `none` record with only `pending_client` set. The fixture's times are whole seconds (D2). A third case: a record whose `expires_at` has a fraction comes back cut to the second.
- `an_unknown_key_is_damaged_and_not_dropped`: a valid record with one extra top-level key loads as `Damaged`.
- `a_missing_key_is_damaged_and_not_defaulted`: `{"version":1,"issuer":"https://auth.openai.com","state":"none"}` loads as `Damaged`. So does a full `none` record with `notice_shown` removed, and one whose `clients` holds a number. A full `none` record with `account`, `pending_client` and `tokens` all null loads.

**Run:** `cargo test --locked -p fusor-code --bin fusor chatgpt::store`.

### Task 3: The lock, the write, sign-out and forget

**File:** `crates/fusor-code/src/chatgpt/store.rs`.

**Builds on:** `write_whole_via` (Task 1); the lock file opened as `update.rs:83-89` opens one; `try_lock` and its two error cases as `crates/fusor-store/src/lib.rs:278-287` reads them; an explicit unlock on drop as `CheckLock` does (`update.rs:71-78`), because a forked child can hold a copy of the descriptor.

**Change.**

- `struct Locked` holds the open lock file and the Fusor directory. Dropping it unlocks.
- `fn lock(fusor_dir) -> Result<Locked, StoreError>` calls `lock_within(fusor_dir, LOCK_WAIT)`.
- `fn lock_within(fusor_dir, wait: Duration)`: create the directory if missing (D9); open `chatgpt-auth.lock` with create, no truncate, write, mode 0600; loop on `try_lock` (D7). When `wait` runs out: `LockTimeout`. Any other failure: `Io`.
- `Locked::load(&self) -> Result<Option<Record>, StoreError>`: first remove `chatgpt-auth.json.tmp` if it exists, without reading it; then read as the plain `load` does.
- `Locked::write(&self, &Record) -> Result<(), StoreError>`: first apply the load rules of Task 2 to the file on disk. If it is exposed, newer, damaged or from another issuer, return that error and write nothing. A missing file, or one that loads, passes. Then `write_whole_via` to `chatgpt-auth.json` through `chatgpt-auth.json.tmp` with mode 0600. Reason: spec section 8 says nothing repairs or overwrites an unreadable record unasked. Without this check, a later step that treats a load error as "no record" would replace the file and lose its tokens unrevoked.
- `Locked::sign_out(&self) -> Result<Option<Tokens>, StoreError>`: load under the lock; apply D5; write. It returns the tokens it removed, so the caller can tell whether they are the ones it already revoked (spec section 2 revokes before removing). An unreadable record is returned as its error and nothing is written.
- `fn forget(fusor_dir) -> Result<bool, StoreError>`: take the lock; delete the record and the temporary without reading either; return whether a record was there. A missing file is not an error.
- Only `Locked` can write. No function writes the record without the lock. `forget` is the only way past a record that cannot be read.

**Tests,** in the same module:

- `forget_deletes_a_record_it_cannot_read` (spec): for each of the four unreadable files of Task 2, `forget` returns `Ok(true)` and the record is gone. With a stray temporary beside it, that is gone too. On an empty directory it returns `Ok(false)`.
- `a_stray_temporary_file_is_removed_and_never_read` (spec): the record is `signed_out`; the temporary holds a valid `signed_in` record with other tokens. A plain `load` returns the `signed_out` record and leaves the temporary. `Locked::load` returns the `signed_out` record and the temporary no longer exists. A second case has only the temporary: `Locked::load` is `Ok(None)` and the temporary is gone.
- `a_lock_held_too_long_is_a_transient_error` (spec): hold one `Locked`. `lock_within` with a 150 ms wait returns `LockTimeout`; `is_transient()` is true; at least 150 ms passed. A plain `load` works while the lock is held. After the first guard drops, `lock_within` succeeds. `is_transient()` is false for `Damaged`. This runs in one process: the lock is per open file, so two opens of the lock file exclude each other.
- `the_host_id_and_client_ids_survive_sign_out` (spec): write a `signed_in` record with two entries in `clients` and a `pending_client`; plant a `host-id` file. After `sign_out`: `state` is `signed_out`, `tokens` is `None`, `account`, `clients` and `pending_client` are unchanged, the returned tokens are the old ones, the file's text holds neither token, and `host-id` has the same bytes. Then `forget`: the record is gone and `host-id` is still there.
- `sign_out_writes_nothing_without_a_sign_in`: with no record, `sign_out` returns `Ok(None)` and creates no record. A `none` record stays `none`. An `ended` record becomes `signed_out`.
- `a_written_record_has_mode_0600_and_leaves_no_temporary`.
- `a_write_never_replaces_a_record_it_cannot_read`: for each of the four unreadable files of Task 2, `Locked::write` of a fresh `none` record returns the same variant that `load` returns; the file's bytes and mode are unchanged; no temporary is left. After `forget`, the same write succeeds. On an empty directory, and over a readable record, the write succeeds.

The unreadable fixtures are planted with a plain file write, because `Locked::write` refuses to make them.

**Run:** `cargo test --locked -p fusor-code --bin fusor chatgpt::store`, then `cargo clippy --locked -p fusor-code --all-targets -- -D warnings`.

### Task 4: A scanner that learns

**Files:** `crates/fusor-secrets/src/lib.rs`, `crates/fusor-secrets/src/stream.rs`, `crates/fusor-secrets/tests/stream.rs`.

**Today.** `Scanner` holds `known: Arc<KnownSecrets>` and `starts: Arc<[bool; 256]>` (`lib.rs:111-116`), both fixed in `Scanner::new` (`lib.rs:141-153`). `starts` marks the first byte of every known value, so it must change with the known set. `hold`, `may_continue` and `found_at` read both (`lib.rs:201-262`), and `Found` borrows a known value's name (`lib.rs:133-138`). A `StreamRedactor` keeps a clone of the scanner (`stream.rs:21`), copies the look-back once when it is made (`stream.rs:23`, `46`) and reads it in `scan` (`stream.rs:126`). Sessions and tools share one scanner as `Arc<Scanner>` or by clone (`crates/fusor-agent/src/session.rs:409`, `crates/fusor-tools/src/cap.rs:84-87`).

**Change.**

- A private struct, here called `Known`, holds the `KnownSecrets` and the start table. `hold`, `may_continue` and `found_at` move onto it unchanged, so `Found` borrows from it.
- `Scanner` becomes one field: `Arc<RwLock<Arc<Known>>>`. It stays `Clone`, and every clone shares the lock. A private `snapshot()` returns the current `Arc<Known>`. A poisoned lock is read through, as `crates/fusor-store/src/lib.rs:477` does.
- `pub fn learn(&self, name: &str, value: &str)`: under the write lock, build a new `Known` from the current one plus the value, and swap it in. The value is added as written and trimmed, with the same length rule, the same "each value once" rule and the same longest-first order as `from_env` (`lib.rs:52-72`). Move that loop body into one private method on `KnownSecrets` that both use. A value already known, or too short (D12), changes nothing.
- `Scanner`'s `Debug` (`lib.rs:118-125`) reads the names through a snapshot.
- `StreamRedactor`: drop the `hold` field. `push`, `finish` and `finish_cut` each take one snapshot and pass it down to `run`, `scan` and `close_pem`; `scan` reads the look-back and matches from that snapshot. So a chunk is judged against one known set, and the next chunk sees a value learned since.
- No public signature changes except the new method. `Scanner::new`, `empty`, `scan`, `known_hits`, `redact`, `stream` and `stream_without_hits` behave as today.
- Update the module comment (`lib.rs:4-8`) and the `StreamRedactor` comment (`stream.rs:7-11`): a learned value is redacted in bytes pushed after it was learned; bytes a stream has already returned are not recalled.

**Test,** in `tests/stream.rs`, beside `the_look_back_covers_the_longest_known_value_whatever_its_name` (line 250):

- `a_learned_token_is_redacted_by_every_clone_and_an_open_stream` (spec). Make a scanner with no known values. Clone it. A stream finishes once and a value is learned once, so the streams are opened before the `learn`, one pair per cut point: for each of several cut points, a stream from the clone and a stream without hits from the original. Push filler with no secret into every stream. Then `learn("chatgpt token", value)` on the original, where the value is 2048 bytes, longer than `MAX_SECRET_BYTES`. Assert:
  - the clone's `redact` of text holding the value gives `[redacted: chatgpt token]` and one hit, and its `known_hits` finds it;
  - a scanner behind an `Arc` made before the `learn` does the same;
  - each open stream, pushed the value split across two chunks at its pair's cut point and then finished, returns the marker once and no 16-byte run of the value;
  - the scanner's `Debug` text holds the name and not the value;
  - learning the same value again, and learning a 7-character value, change nothing.

**Run:** `cargo test --locked -p fusor-secrets`. Every existing test passes unchanged; `stream_output_equals_whole_redaction` (`tests/stream.rs:179`) is the guard that streams still equal whole-text redaction. Then `cargo build --locked --workspace --tests`, because six other crates use `fusor-secrets`.

### Task 5: The commit capture treats both names as secret

**File:** `crates/fusor-git/src/secret.rs`.

**Builds on:** `secret_file_name(name, lower)` (lines 34-43), which `is_secret_name` (lines 51-73) calls with the folded name and with the lowercased name.

**Change.**

- Add `pub const TOKEN_FILE_NAMES: [&str; 2] = ["chatgpt-auth.json", "chatgpt-auth.json.tmp"];` with a comment: these are Fusor's sign-in token file and its temporary; they are kept apart from `SECRET_NAMES` because a policy test pins that list to the policy's own copy.
- In `secret_file_name`, the first test (line 35) also returns true when `TOKEN_FILE_NAMES` contains `name`.
- `SECRET_NAMES` (lines 14-23) does not change.

**Test,** in the file's `tests` module:

- `both_token_file_names_are_secret_names`: `is_secret_name` is true for `chatgpt-auth.json`, `a/b/chatgpt-auth.json.tmp` and `ChatGPT-Auth.JSON`. It is false for `chatgpt-auth.lock`, `host-id` and `chatgpt-models.json`.

**Run:** `cargo test --locked -p fusor-git --lib secret`. Then `cargo test --locked -p fusor-policy --test worker toolchain_secrets_cover_spike_17_names`, which must still pass: it proves the pinned list was left alone.

### Task 6: The policy edit

**Files:** `crates/fusor-policy/src/paths.rs`, `crates/fusor-policy/tests/evaluate.rs`. Read "The limit on the policy crate" above first.

**Builds on:** `FUSOR_SECRET_FILES` (`paths.rs:29`) is read by `secret_path_in` (`paths.rs:196`), `holds_secret_in` (`paths.rs:247`) and `glob_may_hit_secret` (`paths.rs:277`). So one constant covers a named file, a recursive read of a directory above it, and a glob.

**Change.** The constant gains the two names. Its doc comment gains "and the ChatGPT sign-in's token file and its temporary". The formatter will put the array on several lines.

**Test,** in `tests/evaluate.rs`, after `fusor_credentials_file_is_secret` (lines 294-338) and built from the same helpers (`policy`, `policy_with`, `allow`, `call`, `kind`, `assert_bash`, `assert_always_denied`):

- `the_file_tools_cannot_read_the_token_file_or_its_temporary` (spec). With the rules `Bash(cat *)` and `Read(**)` allowed:
  - Read of `~/.fusor/chatgpt-auth.json`, `/hm/u/.fusor/chatgpt-auth.json`, `/hm/u/.fusor/chatgpt-auth.json.tmp` and `/hm/u/.fusor/ChatGPT-Auth.JSON` is `deny`;
  - Write to `/hm/u/.fusor/chatgpt-auth.json`, with a `content`, is `deny`;
  - `cat ~/.fusor/chatgpt-auth.json`, `cat ~/.fusor/chatgpt-auth.json.tmp` and `cat ~/.fusor/chatgpt-*` are `deny`, and `assert_always_denied` holds for the first;
  - Read of `/hm/u/.fusor/host-id` and `/hm/u/.fusor/chatgpt-auth.lock` is `allow`: they hold no secret;
  - with Fusor's directory at `/tmp/fh` (`policy_with`), Read of `/tmp/fh/chatgpt-auth.json` is `deny`.

**Run:** `cargo test` takes one name before `--` and any number after it, so several names go after `--`. `cargo test --locked -p fusor-policy --test evaluate -- the_file_tools_cannot_read fusor_credentials_file_is_secret`, then `cargo test --locked -p fusor-policy --lib -- --skip bash_reads_accepted_inputs_the_same_way`. The skipped test starts a shell, which the builder's sandbox cannot do; the integrator runs the whole of that crate's tests. Then `git diff --stat -- crates/fusor-policy` must show only these two files.

### Task 7: The search walk skips the token files and the set-aside key file

**Files:** `crates/fusor-tools/src/walk.rs`, `crates/fusor-tools/tests/files.rs`.

**Builds on:** `child_is_secret` (`walk.rs:204-231`). Its second test (`walk.rs:212-213`) runs the full policy check, with the real Fusor directory, only for an entry named `trust.json` or under `/proc`. The search root itself gets the full check in `search_root` (`crates/fusor-tools/src/lib.rs:360-376`), so a search pointed straight at the token file is refused once Task 6 is in.

**Change.**

- Add a private constant in `walk.rs`: the folded names that are secret only in Fusor's directory: `trust.json`, `chatgpt-auth.json`, `chatgpt-auth.json.tmp`, `credentials.json.bad`. Its comment says three things. It holds every name in the policy's `FUSOR_SECRET_FILES` that `fusor_policy::is_secret_name` does not already match; today that is all of them but `credentials.json`. The policy's constant is private, so this list is kept by hand and no test pins the two together. A name added there must be added here.
- `credentials.json.bad` is the file `fusor setup` sets a rejected credentials file aside as (`crates/fusor-code/src/credentials.rs:112`). It can hold a working provider key, and the walk lists it today.
- At `walk.rs:212`, the test `fusor_policy::fold(&name) == "trust.json"` becomes "the folded name is in that constant". The rest of the function is unchanged.
- Update the function's comment (`walk.rs:199-203`).

**Tests.**

- In `walk.rs`, the unit test `walk_never_yields_secrets_git_or_links_out` plants files from a list that holds `"fusor/trust.json"` (line 328). Add `"fusor/chatgpt-auth.json"`, `"fusor/chatgpt-auth.json.tmp"` and `"fusor/credentials.json.bad"` to the list. The two expected lists (lines 356-363) stay as they are. This fails before the change.
- In `tests/files.rs`, new `a_search_of_the_fusor_directory_skips_the_token_file_and_its_temporary`, modelled on `trust_file_is_skipped_when_fusor_dir_is_given_through_a_link` (line 1009). The fixture's Fusor directory is `base/fusor`, beside the project (`files.rs:24-63`). Write `chatgpt-auth.json`, `chatgpt-auth.json.tmp`, `credentials.json.bad` and `notes.txt` there, each holding `SECRET_MARKER`. Assert:
  - Grep for `SECRET_MARKER` with `path` set to that directory names only `notes.txt`;
  - Glob for `*` with `path` set to that directory lists `notes.txt` and none of the three secret files;
  - Grep with `path` set to `chatgpt-auth.json` itself, to the temporary, and to `credentials.json.bad`, is an error and its text holds no `SECRET_MARKER`.

**Run:** `cargo test --locked -p fusor-tools --lib walk`, then `cargo test --locked -p fusor-tools --test files -- a_search_of_the_fusor_directory trust_file_is_skipped grep_never_reads_secret_files glob_never_lists_secret_files`.

## Verification

**The builder runs,** after the last task, from the repository root:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo test --locked -p fusor-secrets
cargo test --locked -p fusor-code --bin fusor -- credentials:: chatgpt::
cargo test --locked -p fusor-git --lib secret
cargo test --locked -p fusor-policy --lib -- --skip bash_reads_accepted_inputs_the_same_way
cargo test --locked -p fusor-policy --test evaluate -- the_file_tools_cannot_read fusor_credentials_file_is_secret
cargo test --locked -p fusor-policy --test worker toolchain_secrets_cover_spike_17_names
cargo test --locked -p fusor-tools --lib walk
cargo test --locked -p fusor-tools --test files -- a_search_of_the_fusor_directory trust_file_is_skipped grep_never_reads_secret_files glob_never_lists_secret_files
```

The first two are what the repository's pre-commit hook runs (`.githooks/pre-commit`). The third is the second lint run of the continuous build. Add `--offline` to each if the sandbox needs it.

**The builder cannot run, and leaves to the integrator:**

- the hook itself, because the builder cannot commit;
- `cargo test --locked -p fusor-code`: its integration tests start the `fusor` binary;
- `cargo test --locked -p fusor-git`: its integration tests start `git`;
- `cargo test --locked -p fusor-policy` and `cargo test --locked -p fusor-tools` in full: some of their tests start commands;
- `cargo test --locked -p fusor-agent -p fusor-supervisor`: they use the scanner Task 4 changes, and some start commands;
- `cargo test --locked -p fusor-tui --lib`: the sixth crate that uses the scanner.

The integrator runs those six before the first push. The continuous build runs the whole workspace.

## Out of scope

Do not start any of this. Each belongs to a later step.

- Creating or reading the host identifier's content. Random bytes, `getrandom`, `sha2`, `base64`, `ring`.
- The browser flow, the listener, the ID token, the token exchange, refresh, revocation, and any network call.
- The transition to `ended` after a refused refresh, and its "still holds the refused token" check. Step 2 adds it to `store.rs`.
- Calling `Scanner::learn` from anywhere but tests.
- Any use of the record at launch: which access is chosen, the launch stops, the destinations line.
- `fusor login`, `fusor logout`, `--forget` as commands; any change to `main.rs` beyond the one `mod` line; any change to `setup.rs`, `launch.rs`, `headless.rs` or `update.rs`.
- The provider, the error classes, cost, the prompts, the settings key, the schema bump, the model list file.
- README, `SECURITY.md`, `docs/headless.md` and the changelog.
- `fusor-tools/src/env.rs`: no token goes into an environment variable, so nothing changes there.
- Any policy change beyond the limit above. A check that pins the walk's list to the policy's private constant.

## How the reviewer checks it

1. `git diff --stat 8de82c3 -- crates/fusor-policy` shows two files. In `src/paths.rs` the only change is `FUSOR_SECRET_FILES` and its comment. In `tests/evaluate.rs` the only change is one added function.
2. `Cargo.toml` files and `Cargo.lock` are unchanged.
3. `SECRET_NAMES` in `fusor-git` is unchanged, and `toolchain_secrets_cover_spike_17_names` passes.
4. Every test named in the spec's step 1 exists under that name: five record tests in `store.rs` (among about twelve there), one in `fusor-secrets/tests/stream.rs`, one in `fusor-policy/tests/evaluate.rs`.
5. Remove the three new names from the constant in `walk.rs` and run `cargo test -p fusor-tools --lib walk`: it fails and lists all three files. Put them back. The constant's comment names `credentials.json` as the one policy name it leaves out.
6. In `store.rs`: no write path exists outside `Locked`; `Locked::write` applies the load rules to the file on disk before it writes, and `a_write_never_replaces_a_record_it_cannot_read` proves it for all four unreadable files; `forget` is the only function that removes or replaces a record it cannot read; `Tokens` and `Record` have no `Debug`; no error message is built from file content; the temporary's name is the fixed one; the plain `load` never touches the temporary.
7. In `fusor-secrets`: one lock holds both the known values and the start table; a stream takes one snapshot per call and keeps no copy of the look-back; no lock is taken per byte.
8. `write_whole`'s three other callers are untouched, and the files they write get the same temporary name as before.
9. Nothing outside tests calls the `chatgpt` module, and `fusor --help` prints what it printed at the base commit.
10. None of the items under "Out of scope" appears in the diff.
