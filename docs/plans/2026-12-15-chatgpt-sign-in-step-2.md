# ChatGPT sign-in, step 2: the flow, as a library with no command

**Spec:** `docs/specs/2026-12-15-chatgpt-sign-in.md`, build order step 2, with sections 2, 3, 4, 8 and 9.
**Earlier plan:** `docs/plans/2026-12-15-chatgpt-sign-in-step-1.md`. Its decisions D1 to D13 still hold.
**Base commit:** `b725aa2` on `main`. Every file and line reference below was read at that commit.
**Shape:** three pull requests, 2a, 2b and 2c, in that order. Each builds and passes alone. Each has its own files, tasks, commands and reviewer list below.

| Part | What it adds | Base | Size, tests included |
|---|---|---|---|
| 2a | Random values, the host identifier, the issuer and its endpoints, the listener, the ID token check, the fake issuer for tests | `b725aa2` | about 1,250 lines |
| 2b | The token endpoint, revocation, the authorisation URL, sign-in and switch | `main` after 2a merges | about 1,150 lines |
| 2c | Refresh and sign-out | `main` after 2b merges | about 800 lines |

Step 2 as one pull request would be about 3,200 changed lines, so it is split. Two halves would each still be near 1,600 lines, so there are three parts. The seams: 2a has no code that holds a token; 2b obtains tokens; 2c renews and removes them.

> **Execution.** The builder has this plan, the spec and the repository. The builder has no network, cannot commit, cannot run a test that starts a child process, and cannot open a browser. No test in this step does either: every test talks only to servers it starts itself, in its own process, on `127.0.0.1`. If the builder's sandbox refuses even a loopback socket, the builder says so and leaves those tests to the integrator ("Verification", in each part).

## Spec corrections needed

Each was checked against the code at the base commit. The plan works as written below; the owner may rule otherwise.

1. **The spec does not list the six scopes.** Section 2 says "the six scopes" and names only `chatgpt.tokens.use.direct`. The builder cannot read OpenAI's pages. See "Needs the integrator first".
2. **The spec does not name the authorisation parameter that carries the host identifier.** Section 2 says only "the host identifier". Same remedy.
3. **The spec does not list the refresh refusal codes.** Section 2 says "the errors page's refusal codes and `invalid_client`". The only token-endpoint refusal the spec names is `invalid_grant` (section 8, for the code exchange). Same remedy.
4. **The spec gives no field names for the discovery document, the token request, the token response or the revocation request.** This plan uses the standard names (table "Protocol facts"). Each is marked "to verify on the first live run".
5. **Step 2 needs more files than the spec lists.** The spec lists `flow.rs`, `listener.rs` and `idtoken.rs`. This plan adds `random.rs`, `host.rs`, `issuer.rs`, `token.rs`, `refresh.rs`, a test-only `fake.rs` and one test key file. It changes `chatgpt/mod.rs`, `chatgpt/store.rs`, both `Cargo.toml` files and `Cargo.lock`.
6. **"All in the lock file already" is true, and the lock file still changes.** `Cargo.lock` holds `sha2`, `getrandom`, `base64` and `ring`, but `fusor-code` depends on none of them directly today (`crates/fusor-code/Cargo.toml:15-37`). Adding them adds four lines to `fusor-code`'s entry in `Cargo.lock` and downloads nothing. Checked by trial at the base commit. The lock file holds several versions of three of them; "Dependencies" names the one to use.
7. **`Scanner::learn` takes a name.** Section 4 says `learn(value)`. The merged method is `learn(name, value)` (`crates/fusor-secrets/src/lib.rs:172`).
8. **There is no "issuer stored with the tokens" to choose between.** Section 2 says refresh and revocation go "only to the issuer stored with the tokens". The store refuses any record whose `issuer` is not the constant (`store.rs:189-196`) and always writes the constant (`store.rs:302`). So a loaded record's issuer is always `https://auth.openai.com`. This plan sends tokens only to the one `Issuer` value the code holds, and a record with another issuer never loads.
9. **"A failed switch changes nothing" and "`pending_client` is written at once" overlap.** Section 2 says both. This plan reads them together: a failed sign-in or switch leaves `state`, `account`, `clients`, `plan_usage`, `notice_shown` and `tokens` as they were. Only `pending_client` may be set, and a first sign-in may leave a `none` record that holds only it.
10. **Section 9 says the mock is "passed to the library's constructors"; section 2 says a release build has nothing that changes the issuer.** Both hold with the seam in "The issuer seam" below: the constructor that takes a mock exists only in test builds. The `test-rig` gate for whole-program tests (section 9) belongs to step 5, which adds the commands.
11. **`earliest_refresh_at` has no rule.** The spec stores it and tests it but never says how it is set. Decision D9 sets it.
12. **The spec says `fusor login` "opens the browser".** Step 2 is a library with no command and cannot test a child process. This plan gives the URL to a callback. Step 5 writes the opener (D3).

## Needs the integrator first

1. **No crate needs fetching.** Nothing here needs the network for the build. See "Dependencies".
2. **Three protocol values the spec lacks.** The integrator reads OpenAI's sign-in and errors pages and fills these cells before the builder starts 2b. A builder who finds a cell still empty stops and reports; the builder must not guess.

   | Constant in `flow.rs` or `token.rs` | Value | Needed by |
   |---|---|---|
   | `SCOPES`: the six scopes, one of them `chatgpt.tokens.use.direct` | _integrator supplies the other five_ | 2b, Task B3 |
   | `HOST_ID_PARAM`: the authorisation parameter that carries the host identifier | _integrator supplies_ | 2b, Task B3 |
   | `REFRESH_REFUSALS`: the token-endpoint error codes that end a sign-in, beside `invalid_client` | `invalid_grant`, and _any other the errors page lists_ | 2c, Task C2 |

3. **A throwaway RSA key for the fake issuer,** before 2a, if the builder's sandbox has no `openssl`. It signs test ID tokens only. From the repository root:

   ```sh
   mkdir -p crates/fusor-code/src/chatgpt/testdata
   openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -pkeyopt rsa_keygen_pubexp:65537 \
     | openssl pkcs8 -topk8 -nocrypt -outform der \
     > crates/fusor-code/src/chatgpt/testdata/fake-issuer-rsa.der
   ```

   The file is binary. It is not a secret name to the commit capture: `der` is not in `SECRET_EXTENSIONS` (`crates/fusor-git/src/secret.rs:9-11`). The security scan on the pull request reads text patterns; the integrator checks that it stays green.

## Protocol facts this step relies on

Every row is **to verify on the first live run**. "Standard" means the usual name from the OAuth and OpenID Connect standards; the spec does not give it.

| Fact | Value | Source |
|---|---|---|
| Issuer | `https://auth.openai.com` | spec 2 |
| Discovery document | `<issuer>/.well-known/openid-configuration` | spec 2 |
| Discovery keys | `issuer`, `authorization_endpoint`, `token_endpoint`, `jwks_uri`, `revocation_endpoint` | standard |
| Redirect | `http://127.0.0.1:<port>/auth/callback`, port 1455 first | spec 2 |
| Authorise: fixed parameters | `response_type=code`, `code_challenge_method=S256`, `resource=https://api.openai.com/v1` | spec 2; the first two standard |
| Authorise: client | `client_id=dynamic_agent_client` with `agent_name_hint=Fusor` for a new registration; else the pending or the account's client ID | spec 2 |
| Authorise: per attempt | `state`, `nonce`, `code_challenge`, `redirect_uri`, `scope` (space-separated), the host identifier | spec 2; names standard |
| Authorise: optional | `prompt=consent` on re-consent. Never `id_token_hint` or `login_hint` | spec 1, 2 |
| Callback | `state`, then `code` or `error`; `client_id` on a new registration | spec 2 |
| Code exchange | form POST: `grant_type=authorization_code`, `code`, `redirect_uri`, `client_id`, `code_verifier`; no client secret | spec 2; names standard |
| Token response | JSON: `access_token`, `refresh_token`, `id_token`, `expires_in` (seconds), `scope` | standard |
| Token error | JSON: `error`, a short code. `invalid_grant`, `invalid_client` | spec 2, 8 |
| ID token | RS256; claims `iss`, `aud`, `exp`, `nonce`, `sub`, `email` | spec 2 |
| Key set | JSON `keys`, each with `kty`, `kid`, `n`, `e`, and perhaps `alg` and `use` | standard |
| Refresh | form POST: `grant_type=refresh_token`, `refresh_token`, `client_id`; no `scope`; the refresh token rotates | spec 2; names standard |
| Revocation | form POST: `token`, `token_type_hint=refresh_token`, `client_id`; an empty 200 is success | spec 2; names standard |
| Plan scope | `chatgpt.tokens.use.direct` | spec 2 |

## Goal

After 2c the repository has, in a module nothing calls yet: a browser sign-in that stores tokens in the step 1 record, a switch of account, a refresh, and a sign-out with revocation. Nothing a person can reach changes. No command, flag, setting or output changes.

## Token safety: the rules for all three parts

Token safety is the point of this step. Each task below repeats what applies to it. A "secret" here is an access token, a refresh token, an ID token, an authorisation code or a PKCE verifier.

- **S1. Learn first.** The function that parses a token response hands the access token, the refresh token and the ID token to `Scanner::learn` before it returns. So no caller can use a token the scanner does not know. The listener's caller learns the code as soon as the callback returns it. The verifier is learned when it is made. Tokens loaded from the record are learned before any request uses them.
- **S2. No `Debug` on a holder.** A secret in memory is a `secrecy::SecretString` (already used in `crates/fusor-code/src/setup.rs:17`) or a field of the step 1 `Tokens`. A struct that holds one has no `Debug`. So a test takes an error with `.err().unwrap()`, never `unwrap_err()` (step 1, D11).
- **S3. Errors are closed.** Every error type in the module is an enum that implements `Debug`. No variant holds a request line, a query, a URL with a query, a response body, a claim value, an `error_description`, or a `reqwest::Error`. A code from the server is kept only when it is 1 to 64 characters of `a-z`, `0-9` and `_`; anything else becomes the fixed word `unknown`.
- **S4. No printing and no deliberate panic.** Code outside tests in `src/chatgpt/` has no `println!`, `eprintln!`, `print!`, `eprint!`, `dbg!`, `tracing::`, `log::`, `.unwrap()`, `.expect(`, `panic!`, `unreachable!`, `todo!`, `unimplemented!` or `assert!` family macro. Untrusted bytes are read with `get`, never by index. A guard test enforces the list (Task A6).
- **S5. Nothing in a process argument or the environment.** This step starts no process and reads no environment variable. A guard test enforces it (Task A6).
- **S6. The browser URL.** The authorisation URL holds `state`, `nonce` and the challenge, and no secret as defined above. The verifier never enters any URL. Fusor requests the authorisation URL from nowhere; only the browser does.
- **S7. Fixtures.** Test values are plain words such as `fake-access-token`, as in `store.rs:442-443`. Test ID tokens are signed when the test runs. No token-shaped literal and no real account is committed. The one key file signs test tokens only.
- **S8. The ID token is discarded.** It is verified, its `sub` and `email` are copied out, and it is dropped. It is never written to the record; the record has no field for it (`store.rs:279-312`).

## The issuer seam

The spec forbids any issuer override in a release build, loopback included. Tests must still reach a fake. The design:

```rust
// crates/fusor-code/src/chatgpt/issuer.rs
pub(crate) struct Issuer { base: Url, text: String }      // both fields private

impl Issuer {
    pub(crate) fn openai() -> Self                         // built from store::ISSUER; the only one outside tests
}

#[cfg(test)]
mod tests {
    impl super::Issuer {
        pub(crate) fn fake(uri: &str) -> Self              // accepts only http://127.0.0.1:<port>
    }
}
```

- `Issuer` has private fields, so only `issuer.rs` can build one. Outside tests it has one constructor, which takes no argument.
- `Issuer::fake` is defined inside the file's `#[cfg(test)] mod tests`. A build without `cfg(test)` does not contain it, so a call to it does not compile. `cargo build` and `cargo build --release` never set `cfg(test)`. No feature and no `debug_assertions` gate is involved.
- `IssuerClient::new(Issuer)` is the only way to get an HTTP client for sign-in. `Endpoints` has private fields and is built only by `IssuerClient::discover`, which refuses any endpoint that `Issuer::owns` rejects. Every function that sends a secret takes `&IssuerClient` and reads URLs only from its `Endpoints`. No function takes a URL or a host as text.
- `Issuer::owns(&Url)` is true when the URL has the issuer's scheme, host and port, and no user name or password. For `openai()` the scheme is `https`, so the spec's "`https` on the issuer's host" follows.
- The guard test `a_release_build_has_no_issuer_override` (Task A6) reads the module's source and fails on an environment read, a feature gate, a `debug_assertions` gate or a second constructor.
- Other modules' tests call `Issuer::fake(&server.uri())`. That works because an inherent method may be defined in any module of the crate.

## Dependencies

All four are already compiled into `fusor-code` through other crates (checked with the dependency tree at the base commit). None is fetched.

| Crate | Version in `Cargo.lock` to use | Why | Today |
|---|---|---|---|
| `getrandom` | 0.3.4 | 32 random bytes for `state`, `nonce` and the verifier; 16 for the host identifier. OS random source. | Workspace dependency (`Cargo.toml:34`); used as `getrandom::fill` in `crates/fusor-tools/src/envelope.rs:56`. The lock file also has 0.2.17 and 0.4.3; do not use them. |
| `sha2` | 0.11.1 | The PKCE challenge; the constant-time comparison (D5). | Workspace dependency (`Cargo.toml:66`); used as `Sha256::digest` in `crates/fusor-git/src/user_repo.rs:403`. The lock file also has 0.10.9. |
| `base64` | 0.22.1 | URL-safe, unpadded encoding of random values and the challenge; decoding the ID token's three parts and a key's `n` and `e`. | In the lock file through `reqwest`. New workspace entry. The lock file also has 0.23.1; pin `"0.22.1"` so the resolver keeps the one `reqwest` uses. |
| `ring` | 0.17.14 | RS256 verification: `ring::signature::RsaPublicKeyComponents { n, e }.verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, message, signature)`. In tests only: `ring::rsa::KeyPair::from_pkcs8` and `sign` with `ring::signature::RSA_PKCS1_SHA256` to sign fake ID tokens. Default features (`alloc` is needed for RSA). | In the lock file through `rustls`. New workspace entry. Its licence already passes the licence check, because the crate is already in the graph (`deny.toml`). |

Not added, and why:

- **No JWT crate, no browser-opener crate** (spec). **No `uuid` change:** the workspace's `uuid` has only `v7` (`Cargo.toml:81`); the version-4 form is 16 random bytes with six bits set, written by hand.
- **No `subtle`, and not `ring::constant_time`:** `ring` 0.17.14 marks `verify_slices_are_equal` deprecated, and the lint run fails on a deprecation. See D5.
- **No `serde`:** JSON is read through `serde_json::Value`, as step 1 does (step 1, D1).
- **No `hyper` or `httparse` as a direct dependency:** the listener reads one request line and one header by hand (D4).
- **`reqwest`, `url`, `secrecy`, `serde_json`, `time`, `tokio`, `tempfile`, `wiremock`** are already dependencies of `fusor-code` (`crates/fusor-code/Cargo.toml:28-37`, `60-62`). `tokio` gains the features `net` and `io-util` for the listener; that changes no lock entry.

**The manifest edit (Task A1)** and its check, offline:

```sh
cargo metadata --offline --format-version 1 > /dev/null   # rewrites Cargo.lock from the local cache
git diff --stat -- Cargo.lock                             # 4 insertions, 0 deletions
cargo metadata --offline --locked --format-version 1 > /dev/null   # exits 0
```

The four inserted lines are `"base64 0.22.1"`, `"getrandom 0.3.4"`, `"ring"` and `"sha2 0.11.1"` in the `fusor-code` entry. Any other change to `Cargo.lock` is a fault: stop and report.

## Decisions the spec leaves open

- **D1. Three pull requests.** Reason: the size table above.
- **D2. File layout.** One file per concern, listed per part. Reason: each file's secrets and tests can be read alone.
- **D3. The URL goes to a callback; the opener is step 5's.** `sign_in` takes `present: impl FnOnce(&str)` and calls it once with the URL. Reason: step 2 has no command, and an opener is a child process the builder cannot test.
- **D4. The listener parses HTTP by hand.** Reason: it accepts one method, one path and one header; a parser crate would be a new direct dependency.
- **D5. Constant-time comparison is a fold over two SHA-256 digests.** `random::same(a, b)` hashes both and ORs the XOR of the 32 byte pairs. Reason: no new crate, and the time does not depend on where the values differ.
- **D6. Every sign-in request times out at 30 seconds,** the spec's figure for refresh. No request is retried except revocation.
- **D7. Bodies are capped.** A discovery document, a key set and a token response over 64 KiB are refused; an ID token over 16 KiB is refused. They are read in chunks, as `crates/fusor-code/src/update.rs:147-153` does. Reason: nothing from the network is read without a limit.
- **D8. Discovery and the key set are fetched each time and kept in memory only.** An `IssuerClient` keeps its `Endpoints` after the first fetch. Nothing is cached on disk. Reason: the record's schema is closed (step 1, D3).
- **D9. `earliest_refresh_at` is the time the tokens were stored plus 60 seconds.** Reason: a server that issues very short tokens cannot make Fusor refresh on every request.
- **D10. `notice_shown` becomes false whenever a sign-in stores tokens.** A refresh keeps it. Reason: the spec shows the notice in "the first chat after a sign-in".
- **D11. A re-authorisation does not revoke the tokens it replaces; a switch does.** Reason: the spec revokes only on a switch, and revoking a refresh token of the same client may end the new grant too. To verify on the first live run.
- **D12. Tokens that will not be stored are revoked, best effort.** This covers a sign-in refused for another account or a bad ID token. The outcome is ignored. Reason: nothing would ever hold or revoke them otherwise.
- **D13. `aud` must be the client ID as a string, or an array with that one entry.** Reason: the strictest reading; a second audience is not expected.
- **D14. `exp` has 60 seconds of leeway.** Reason: clock skew on a person's machine.
- **D15. With a pending client sent, a returned `client_id` is optional and must equal it when present.** Reason: the spec requires one only for a new registration.
- **D16. A malformed `host-id` is an error, never rewritten.** Reason: the spec creates it once, and the programme asks that it be kept.
- **D17. `host-id` is written with mode 0600.** Reason: it holds no secret, and nothing else needs to read it.
- **D18. A first sign-in falls back from port 1455 only when the record already holds a client ID.** With none (no `clients` entry and no `pending_client`) a busy 1455 stops the sign-in and names the port. A given port never falls back. Reason: spec section 2, "unconfirmed".
- **D19. The lock is held across the refresh request, not across discovery.** Reason: the lock is what makes two processes send one refresh; discovery first keeps the hold under the 45-second wait (`store.rs:24`).
- **D20. A displayed email is dropped when it is over 254 characters or holds a control character.** Reason: it is printed to a terminal later.
- **D21. Blocking store calls run on a blocking task,** with `tokio::task::spawn_blocking` as `update.rs:285` does. Reason: `lock_within` sleeps (`store.rs:353-370`).
- **D22. Proxy handling is `reqwest`'s default,** as for the update check (`update.rs:136-142`). Reason: the TLS check still names the issuer.

---

# Part 2a: the pieces that hold no token

**Base:** `b725aa2`. **Branch:** one, from `main`.

## 2a files

| File | Change |
|---|---|
| `Cargo.toml` | Two new workspace entries after `caseless` (line 47): `base64 = "0.22.1"` and `ring = "0.17.14"`, each with a one-line comment. |
| `crates/fusor-code/Cargo.toml` | Add `base64`, `getrandom`, `ring`, `sha2` as `.workspace = true`, in alphabetical place. `tokio` (line 35) gains `"io-util"` and `"net"`. |
| `Cargo.lock` | Four lines, by the command in "Dependencies". |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `host`, `idtoken`, `issuer`, `listener`, `random`, and `#[cfg(test)] mod fake;`. A `tests` module with the two guard tests. |
| `crates/fusor-code/src/chatgpt/random.rs` | New. Random values, base64url, the challenge, the comparison. |
| `crates/fusor-code/src/chatgpt/host.rs` | New. The host identifier. |
| `crates/fusor-code/src/chatgpt/issuer.rs` | New. `Issuer`, `IssuerClient`, `Endpoints`, discovery, bounded GET. |
| `crates/fusor-code/src/chatgpt/listener.rs` | New. The loopback listener. |
| `crates/fusor-code/src/chatgpt/idtoken.rs` | New. The key set and the ID token check. |
| `crates/fusor-code/src/chatgpt/fake.rs` | New, test only. The fake issuer. |
| `crates/fusor-code/src/chatgpt/testdata/fake-issuer-rsa.der` | New. The throwaway key. |

`crates/fusor-code/src/main.rs` does not change: `mod chatgpt;` already carries the dead-code allowance (`main.rs:5-6`). `store.rs` does not change in 2a.

**House rule for every new file:** tests sit in one `#[cfg(test)] mod tests` at the end of the file, as in `store.rs:437-438`. The guard tests rely on it.

## 2a tasks

Each task: write the tests first and see them fail, then the code, then run the task's command. "Fails first" means the test does not compile or does not pass before the code is written.

### Task A1: dependencies and the module skeleton

**Change.** The three manifest and lock edits above. In `mod.rs`, after `pub(crate) mod store;` (line 3), the new module lines, each file starting empty but for its module comment. Create the key file if it is not there ("Needs the integrator first", item 3).

**Run:** the three commands in "Dependencies", then `cargo build --locked --offline -p fusor-code`.

**Token safety.** Nothing here holds a secret. The key file signs test tokens only (S7).

### Task A2: random values and the host identifier

**Files:** `random.rs`, `host.rs`.

**Builds on:** `getrandom::fill` (`crates/fusor-tools/src/envelope.rs:56`); `Sha256::digest` (`crates/fusor-git/src/user_repo.rs:403`); `store::host_id_path` (`store.rs:38-40`); the directory creation in `lock_within` (`store.rs:332-339`).

**Change, `random.rs`,** all `pub(crate)`:

- `struct RandomError;` with `Debug` and `Display` ("the system random source failed").
- `fn bytes<const N: usize>() -> Result<[u8; N], RandomError>`.
- `fn encode(bytes: &[u8]) -> String` and `fn decode(text: &str) -> Option<Vec<u8>>`: base64url, no padding. `decode` refuses padding and any other alphabet.
- `fn public32() -> Result<String, RandomError>`: 32 random bytes, encoded (43 characters). For `state` and `nonce`.
- `fn verifier(scanner: &Scanner) -> Result<SecretString, RandomError>`: the same, learned under the name `chatgpt sign-in verifier` before it is returned (S1).
- `fn challenge(verifier: &SecretString) -> String`: `encode(SHA-256(verifier))`.
- `fn same(a: &[u8], b: &[u8]) -> bool` (D5).

**Change, `host.rs`:**

- `enum HostIdError { Malformed { path }, Io { path, error }, Random }` with `Debug` and `Display`. `Malformed` says the file is not a host identifier and names it.
- `fn load_or_create(fusor_dir: &Path) -> Result<String, HostIdError>`. Read `host-id`. If it is `urn:uuid:` and a version-4 UUID in lower-case hyphenated form, with nothing else but one optional final newline, return it. If the file is missing: create the directory as `lock_within` does; make 16 random bytes; set the version and variant bits; open the file with create-new and mode 0600; write the text and a newline; sync. If create-new finds the file already there, another process won: read theirs. Anything else in the file is `Malformed` (D16).

**Tests,** each file's own module:

- `the_challenge_is_the_s256_of_the_verifier`: for the verifier `dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk` the challenge is `E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM` (the worked example of the PKCE standard, RFC 7636 appendix B).
- `random_values_are_43_url_safe_characters_and_differ`: two `public32` values differ, are 43 characters, and decode to 32 bytes. A `verifier` is redacted by the scanner it was given.
- `same_compares_whole_values`: equal, different length, different last byte, both empty.
- `decode_refuses_padding_and_the_standard_alphabet`.
- `the_host_id_is_made_once_and_is_a_version_4_urn`: on an empty directory the value matches the form, the file has mode 0600, and a second call returns the same value. The directory is created with mode 0700 when missing.
- `a_malformed_host_id_is_an_error_and_is_left_alone`: the file holds other text; the call is `Malformed`; the bytes are unchanged.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::random chatgpt::host`.

**Token safety.** The verifier is a secret: it is a `SecretString`, learned before return, and `challenge` is the only function that exposes it in 2a. `state` and `nonce` are not secrets (S6). `RandomError` holds nothing. The host identifier is not a secret (spec 4).

### Task A3: the issuer, its client and discovery; the fake issuer

**Files:** `issuer.rs`, `fake.rs`.

**Builds on:** `store::ISSUER` (`store.rs:22`); the client built in `update.rs:136-142` (no redirect, no retry, a user agent, a timeout) and its bounded read (`update.rs:147-153`); the mock-server fixture in `update.rs:192-236` and its redirect test (`update.rs:368-376`).

**Change, `issuer.rs`,** all `pub(crate)`:

- `Issuer`, `Issuer::openai`, `Issuer::owns`, `Issuer::as_str` (the text exactly as in `store::ISSUER`, no final slash), as in "The issuer seam". `Issuer::fake` in the tests module; it panics unless the text is `http://127.0.0.1:` and a port.
- `enum HttpError { Timeout, Connect, Redirect, Status(u16), TooLarge, NotJson, Other }`: `Debug`, `Display`, nothing borrowed from `reqwest` (S3). Any 3xx answer is `Redirect`.
- `struct IssuerClient { issuer, http: reqwest::Client, endpoints: tokio::sync::OnceCell<Endpoints> }`. `IssuerClient::new(issuer) -> Result<Self, HttpError>` builds the client with `redirect(Policy::none())`, `retry(reqwest::retry::never())`, a 30-second timeout (D6), the user agent `fusor-code/<version>` and `https_only(true)` when the issuer's scheme is `https`.
- `struct Endpoints { authorization, token, jwks, revocation: Url }`, private fields, read through four methods. No constructor but discovery.
- `enum DiscoveryError { Http(HttpError), Malformed, WrongIssuer, ForeignEndpoint { name: &'static str } }`. `ForeignEndpoint` names the key, never the URL it held.
- `async fn discover(&self) -> Result<&Endpoints, DiscoveryError>`: GET the discovery document once per client (D8); the document's `issuer` must equal `Issuer::as_str` exactly; each of the four URLs must parse and pass `owns`.
- `async fn get_json(&self, url: &Url) -> Result<Value, HttpError>`, private to the module tree (`pub(super)`): refuses a URL that fails `owns`; bounded by D7.

**Change, `fake.rs`** (test only): `struct FakeIssuer` holding a `wiremock::MockServer`. `FakeIssuer::start()` mounts a discovery document whose endpoints are on the server itself. Methods: `issuer() -> Issuer`, `client() -> IssuerClient`, `uri()`, `requests_to(path) -> usize`, and `with_discovery(value)` to mount a changed document. 2a adds the key set in Task A5; 2b and 2c add the token and revocation endpoints.

**Tests,** in `issuer.rs`:

- `the_real_issuer_owns_only_https_urls_on_its_own_host`: `Issuer::openai().as_str()` equals `store::ISSUER`. `owns` is true for `https://auth.openai.com/oauth/token`. It is false for `http://auth.openai.com/x`, `https://auth.openai.com:8443/x`, `https://auth.openai.com.example.test/x`, `https://example.test/x`, `https://user@auth.openai.com/x`, `https://127.0.0.1/x` and `http://127.0.0.1:1455/x`.
- `discovery_reads_the_four_endpoints_once`: two `discover` calls make one request.
- `an_endpoint_off_the_issuers_host_stops_discovery`: for each of the four keys in turn, the document names a second mock server; the result is `ForeignEndpoint` with that key; the second server got no request; the error's text holds no URL.
- `a_discovery_document_for_another_issuer_is_refused`: `issuer` is another text, or the same with a final slash.
- `discovery_follows_no_redirect_and_caps_the_body`: a 302 to a second server is `Http(Redirect)` and the second server got no request; a 70 KiB body is `Http(TooLarge)`; a 500 is `Http(Status(500))`; text that is not JSON is `Http(NotJson)`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::issuer`.

**Token safety.** No secret exists yet. This task makes the walls the later ones rely on: endpoints only on the issuer's host, no redirect, no error that holds a URL or a body.

### Task A4: the listener

**File:** `listener.rs`.

**Builds on:** `tokio::net::TcpListener`; `random::same`; `url::form_urlencoded` for the query.

**Change,** all `pub(crate)` unless said:

- `const PORT: u16 = 1455;` and `const PATH: &str = "/auth/callback";`.
- `struct Limits { wait, read: Duration, cap: usize, connections: usize }` and `Limits::SPEC`: five minutes, five seconds, 8192 bytes, eight.
- `enum Port { Default { may_fall_back: bool }, Given(u16) }` (D18).
- `enum ListenError { PortBusy { port: u16 }, Io(io::ErrorKind), TimedOut }`: `Debug`, `Display`. `PortBusy` names the port.
- `struct Listener`. `Listener::bind(port: Port) -> Result<Self, ListenError>` binds `127.0.0.1` and the port: 1455, then port 0 only when it may fall back; a given port exactly. `redirect_uri() -> String` is `http://127.0.0.1:<port>/auth/callback`. A private `bind_from(first: u16, may_fall_back: bool)` lets a test name another first port.
- `enum Callback { Code { code: SecretString, client_id: Option<String> }, Denied { error: String } }`. No `Debug` (S2). `error` is cleaned as S3 says. `client_id` is kept only when it is 1 to 128 printable ASCII characters with no space; otherwise the request is treated as having none.
- `async fn wait(self, state: &str) -> Result<Callback, ListenError>` calls a private `wait_within(self, state, &Limits)`.

**How a connection is served.** At most `connections` at once: a permit is taken before `accept`, so a ninth connection waits in the kernel's queue. Read until the blank line, the cap, or the read timeout. Over the cap, timed out, or not a well-formed request line: close with no answer. Then, in this order:

1. Method `GET`, path exactly `/auth/callback`, and exactly one `Host` header equal to `127.0.0.1:<port>`: otherwise 404.
2. Exactly one `state` parameter, equal to the expected one by `random::same`: otherwise 400.
3. Exactly one of `code` (not empty) or `error`: otherwise 400.
4. Answer 200, close the listening socket, and return the callback.

After a 404 or a 400 the wait goes on. When `wait` runs out: `TimedOut`. Every answer has `Connection: close`, `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, `Content-Type: text/plain; charset=utf-8` and one of four fixed bodies. The 200 bodies are "Fusor received the sign-in. Return to your terminal." and "The sign-in was not completed. Return to your terminal." Nothing from the request is ever echoed.

**Tests** (the first three are the spec's). Each binds port 0 with `Port::Given(0)` and writes raw requests over `tokio::net::TcpStream`:

- `a_callback_with_the_wrong_state_gets_400_and_the_wait_continues`: a wrong `state`, a missing one and a doubled one each get 400. A right `state` with neither `code` nor `error` gets 400. Then the right `state` with a code gets 200, and `wait` returns that code and the `client_id` sent with it. A new connection to the port is then refused. No answer body holds any query value. A second run: the right `state` with `error=access_denied` returns `Denied` with that word; with `error` set to text holding a space and a quote it returns `unknown`.
- `the_listener_binds_loopback_only_and_refuses_another_host_header`: the bound address is `127.0.0.1`. Each of these gets 404, though it carries the right `state` and a code, and the wait goes on: `Host: localhost:<port>`, `Host: 127.0.0.1:<other port>`, `Host: 127.0.0.1` with no port, no `Host`, two `Host` headers, `POST`, the path `/auth/callback/` and the path `/`. Then a correct request ends the wait.
- `a_slow_or_oversized_request_is_dropped_and_a_ninth_connection_waits`: with a 200 ms read limit, a connection that sends half a request line is closed with no bytes sent back; so is one that sends 9 KiB with no blank line. Then, with a 5-second read limit: open eight connections that send nothing; send a correct callback on a ninth; no answer comes within 200 ms; close one of the eight; the ninth gets 200 and `wait` returns.
- `the_wait_ends_after_its_limit`: with a 100 ms wait, `TimedOut`.
- `a_busy_first_port_stops_or_falls_back_as_told`: hold a port with a plain listener. `bind_from(port, false)` is `PortBusy` and its text holds the number. `bind_from(port, true)` binds another port. `Limits::SPEC` holds the spec's four figures and `PORT` is 1455.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::listener`.

**Token safety.** The request line holds the code. It is read into a buffer that is dropped when the connection ends, and no error variant can hold it (S3). `Callback` has no `Debug`. The code leaves the listener only inside a `SecretString`. The answers are fixed text, so a code cannot be reflected into a page. The `Host` check stops another site's page from delivering a callback through a name that resolves to loopback. The listener closes after the one good callback, so a `state` is used once.

### Task A5: the key set and the ID token check

**Files:** `idtoken.rs`, `fake.rs`.

**Builds on:** `IssuerClient::discover` and `get_json` (Task A3); `random::decode` and `random::same`; `fusor_protocol::Timestamp::timestamp_millis` (`crates/fusor-protocol/src/timestamp.rs:46`).

**Change, `idtoken.rs`,** all `pub(crate)`:

- `struct KeySet` (private fields): the RSA keys by `kid`, each as `n` and `e` bytes. `KeySet::parse(&Value) -> Option<KeySet>` keeps a key only when `kty` is `RSA`, `kid` is a string, `n` and `e` decode, `alg` is absent or `RS256`, and `use` is absent or `sig`.
- `async fn fetch_keys(client: &IssuerClient) -> Result<KeySet, IdTokenError>`: GET the discovered key-set URL (D8).
- `struct Expected<'a> { issuer: &'a Issuer, client_id: &'a str, nonce: &'a str }`.
- `struct Claims { sub: String, email: Option<String> }`. No `Debug`.
- `enum IdTokenError { Keys(HttpError), KeysMalformed, TooLarge, Malformed, Algorithm, UnknownKey, Signature, Issuer, Audience, Expired, Nonce, Subject }`: `Debug` and `Display`. Each names the check that failed and holds no claim (S3).
- `fn verify(id_token: &SecretString, keys: &KeySet, expected: &Expected, now: Timestamp) -> Result<Claims, IdTokenError>`, in this order: size (D7); exactly three parts that decode; a header that is a JSON object with `alg` exactly `RS256` (so `none` and `HS256` are refused); a `kid` in the key set; the signature over the first two parts as sent, by the `ring` call in "Dependencies"; then the claims: `iss` equals `Issuer::as_str`; `aud` by D13; `exp` is a number later than `now` less 60 seconds (D14); `nonce` equals the expected one by `random::same`; `sub` is a string that is not empty; `email` is kept when it is a string that passes D20. No claim is read before the signature passes.

**Change, `fake.rs`:** load the key with `include_bytes!("testdata/fake-issuer-rsa.der")`. `FakeIssuer::start` also mounts the key set, with `n` and `e` taken from the key pair's public half (`ring::rsa::PublicKeyComponents::<Vec<u8>>::from(key_pair.public())`), under the `kid` `fake-key`. Add `fn id_token(&self, claims: Value) -> String`, which signs with that key, and `fn id_token_with(&self, header: Value, claims: Value) -> String` for the refusals.

**Tests,** in `idtoken.rs`:

- `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused` (spec). A good token first: `verify` returns its `sub` and `email`. Then one change at a time, each giving the named variant: one byte of the signature flipped (`Signature`); the payload replaced with another and the old signature kept (`Signature`); `alg` `none` with an empty signature, and `alg` `HS256` (`Algorithm`); a `kid` not in the set (`UnknownKey`); another `nonce` (`Nonce`); `aud` another client, and `aud` an array of two (`Audience`); `iss` another issuer (`Issuer`); `exp` two minutes ago (`Expired`), while `exp` thirty seconds ago passes; no `sub` (`Subject`); two parts, and 20 KiB (`Malformed`, `TooLarge`). For each refusal, the error's `Display` and `Debug` text hold no part of the token and no claim value.
- `an_email_that_is_missing_or_unprintable_is_dropped_not_refused` (D20).
- `the_key_set_keeps_only_rsa_signing_keys_and_is_fetched_from_the_issuer`: a set with an EC key, an RSA key marked `use: enc` and a good key keeps one. `fetch_keys` against the fake returns a set that verifies a fake token. A key-set URL that redirects is `Keys(Redirect)`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::idtoken`.

**Token safety.** The ID token arrives as a `SecretString` and `verify` only borrows it; 2b learns it before calling (S1) and drops it after (S8). `Claims` has no `Debug`. No error holds a claim, so a hostile token cannot place text in a message. Decoding uses checked reads, so a short or odd token cannot panic (S4).

### Task A6: the two guard tests

**File:** `chatgpt/mod.rs`, in a `tests` module.

Both tests read every `.rs` file in `src/chatgpt/` at run time, from `concat!(env!("CARGO_MANIFEST_DIR"), "/src/chatgpt")`, and skip `fake.rs`. The "code part" of a file is the text before its last `#[cfg(test)]` line that is followed by `mod tests`. They cover files added in 2b and 2c without change.

- `a_release_build_has_no_issuer_override` (spec). Asserts:
  - no file's code part contains `env::var`, `env::vars`, `env!(`, `option_env!`, `debug_assertions` or `feature =`;
  - `#[cfg(test)]` appears in a code part only in `mod.rs`, once, on the line before `mod fake;`;
  - the code part of `issuer.rs` has exactly one line containing `-> Self` or `-> Issuer` inside `impl Issuer`, and it is `openai`;
  - `Issuer::openai().as_str()` is `https://auth.openai.com` and equals `store::ISSUER`;
  - the text `http://` appears in a code part only in `listener.rs`;
  - `Issuer::fake` is absent from every code part.
- `the_sign_in_code_never_prints_and_has_no_deliberate_panic`. Asserts that no code part contains any entry of the list in S4, or `Command::new`, or `process::`. `store.rs` is included and passes today.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::tests`. To see each fail first: write it before `issuer.rs` has `openai`, then add a second constructor or an `eprintln!` for a moment and watch it fail.

## 2a verification

**The builder runs,** from the repository root. Add `--offline` to each if the sandbox needs it.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: credentials::
git diff --stat -- Cargo.lock crates/fusor-policy
```

The release build proves that nothing outside tests names `Issuer::fake` or `fake.rs`. The last command shows four insertions in `Cargo.lock` and no line for `crates/fusor-policy`.

**The builder cannot run, and leaves to the integrator:**

- the commit hook (`.githooks/pre-commit`), because the builder cannot commit;
- `cargo test --locked -p fusor-code` in full: its integration tests start the `fusor` binary;
- `cargo deny check`: it may need the network. The graph gains no crate, so it should pass unchanged;
- any `chatgpt::` test the sandbox could not run because it refuses a loopback socket. The builder lists them by name.

## 2a: how the reviewer checks it

1. `git diff --stat b725aa2 -- crates/fusor-policy` is empty. `Cargo.lock` has four inserted lines, all in the `fusor-code` entry, and no new `[[package]]`.
2. `Issuer` has private fields and one constructor outside tests. `Endpoints` has no constructor but discovery. No function in the module takes a URL or host as text, other than `Issuer::fake` in tests.
3. Add `pub(crate) fn other(u: &str) -> Self` to `impl Issuer` and run `cargo test -p fusor-code --bin fusor a_release_build_has_no_issuer_override`: it fails. Remove it.
4. `cargo build --release -p fusor-code` passes, and `grep -rn "Issuer::fake\|mod fake" crates/fusor-code/src` shows only test modules and the one gated line in `mod.rs`.
5. The listener binds `127.0.0.1` by address, never by name. The four answer bodies are constants. No error variant in `listener.rs` holds a string from the request.
6. `Callback` and `Claims` have no `Debug`. `verify` checks the signature before it reads a claim, and refuses any `alg` but `RS256` before it looks up a key.
7. The five spec tests of this part exist under their names: three in `listener.rs`, one in `idtoken.rs`, one in `mod.rs`. (The other spec tests are in 2b and 2c.)
8. `fake.rs` and the key file are used only under `cfg(test)`. The key file is binary, and no private key appears as text anywhere.
9. Nothing outside tests calls the module, and `fusor --help` prints what it printed at the base commit.
10. Nothing under "Out of scope" appears in the diff.

---

# Part 2b: sign-in and switch

**Base:** `main` after 2a merges. Before starting, check that items 1 and 2 of the table in "Needs the integrator first" are filled.

## 2b files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/store.rs` | Add `Locked::set_pending_client`. One new test. |
| `crates/fusor-code/src/chatgpt/token.rs` | New. The token endpoint, its response and errors; revocation. |
| `crates/fusor-code/src/chatgpt/flow.rs` | New. The authorisation URL, `sign_in`, the switch. |
| `crates/fusor-code/src/chatgpt/fake.rs` | The token and revocation endpoints; a helper that plays the browser. |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `flow` and `token`. |

No manifest or lock change.

## 2b tasks

### Task B1: writing the pending client

**File:** `store.rs`.

**Builds on:** `Locked::load` (`store.rs:375-378`), `Locked::write` (`store.rs:380-397`), `Record` (`store.rs:68-76`).

**Change.** `Locked::set_pending_client(&self, client_id: &str) -> Result<(), StoreError>`: load under the lock. With no record, write a `none` record that holds only the pending client. With a record, set `pending_client` and write; `state`, `account`, `clients`, `plan_usage`, `notice_shown` and `tokens` do not change. An unreadable record is returned as its error, as `write` already ensures.

**Test:** `a_pending_client_is_written_without_touching_the_sign_in`: on an empty directory the result is a `none` record with the client. Over a `signed_in` record, the record is equal but for `pending_client`. Over each unreadable file of `unreadable()` (`store.rs:495-514`), the error is returned and the bytes are unchanged.

**Run:** `cargo test --locked -p fusor-code --bin fusor chatgpt::store`.

**Token safety.** The record's tokens pass through memory in a `Record`, which has no `Debug`. A client ID is not a secret.

### Task B2: the token endpoint and revocation

**Files:** `token.rs`, `fake.rs`.

**Builds on:** `IssuerClient` and `Endpoints` (2a); `Scanner::learn` (`crates/fusor-secrets/src/lib.rs:172`); `url::form_urlencoded::Serializer` for the body.

**Change, `issuer.rs`:** one more method, `pub(super) async fn post_form(&self, url: &Url, pairs: &[(&str, &str)]) -> Result<(u16, Vec<u8>), HttpError>`. It refuses a URL that fails `owns`, sends `Content-Type: application/x-www-form-urlencoded`, caps the body (D7), and returns any 3xx as `Redirect`.

**Change, `token.rs`,** all `pub(crate)`:

- `struct Grant { access_token, refresh_token: Option<SecretString>, id_token: Option<SecretString>, expires_in: u64, scope: Option<String> }` with `access_token: SecretString`. No `Debug`.
- `enum Refusal { InvalidGrant, InvalidClient, Other(String) }`, where `Other` holds a code cleaned as S3 says.
- `enum TokenError { Refused(Refusal), Transient(HttpError), Malformed }`: `Debug`, `Display`. `fn is_transient(&self)` is true for `Transient` and `Malformed`, and for `Refused(Other(_))`.
- A private `request(client, scanner, pairs) -> Result<Grant, TokenError>`: POST to the discovered token endpoint. A 200 with a JSON object holding a string `access_token` and a number `expires_in` is a grant. Before anything else is done with it, the access token, the refresh token and the ID token are each handed to `scanner.learn`, under the names `chatgpt access token`, `chatgpt refresh token` and `chatgpt id token` (S1). A 4xx with a JSON object holding a string `error` is `Refused`. Anything else is `Transient` or `Malformed`. `error_description` is never read.
- `async fn exchange(client, scanner, code: &SecretString, verifier: &SecretString, redirect_uri: &str, client_id: &str) -> Result<Grant, TokenError>`: the code-exchange row of "Protocol facts".
- `enum Revoked { Yes, No }` and `async fn revoke(client, refresh_token: &SecretString, client_id: &str) -> Revoked`: the revocation row. A 200 is `Yes`. A 5xx or a network error is retried three times, with waits of 250 ms, 500 ms and one second. Anything else, or a fourth failure, is `No`. A private `revoke_with(.., first_wait: Duration)` lets tests wait one millisecond.

**Change, `fake.rs`:** `token_answers(Vec<ResponseTemplate>)` mounts the token endpoint to give the answers in order; `grant(claims, scope) -> ResponseTemplate` builds a success whose ID token is signed for those claims, with the tokens `fake-access-1`, `fake-refresh-1` (the number rises per call); `revocation_answers(Vec<u16>)`; `token_bodies()` and `revocation_bodies()` return the form pairs the fake received.

**Tests,** in `token.rs`:

- `an_exchange_sends_the_form_and_learns_every_token_before_returning`: the fake received exactly the five pairs and no `client_secret`. The scanner given to `exchange` now redacts the access token, the refresh token and the ID token.
- `a_refusal_keeps_only_a_clean_code`: `invalid_grant`, `invalid_client`, `subscription_sharing_x` come back as themselves; a code with a space or 100 characters comes back as `unknown`; an `error_description` planted with `fake-access-1` never appears in the error's text.
- `a_token_answer_that_is_not_a_grant_is_transient_and_prints_nothing`: a 500; a 200 that is not JSON but holds `fake-access-1`; a 200 with no `access_token`; a 302. For each, `is_transient()` is true and neither `Display` nor `Debug` holds any planted token.
- `revocation_retries_a_5xx_three_times_then_gives_up`: answers 503, 503, 200 give `Yes` after three requests; four 503s give `No` after four; a 400 gives `No` after one.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::token`.

**Token safety.** This is where tokens first exist. The code and the verifier travel only in the POST body, never in a URL. The response body is parsed and dropped; no error keeps it, so a malformed body that holds a token cannot be printed. Learning happens inside `request`, so no caller can skip it. `Grant` has no `Debug`. `reqwest`'s own error, which can print a URL, is reduced to `HttpError` at once.

### Task B3: the authorisation URL

**File:** `flow.rs`.

**Builds on:** `Endpoints::authorization` (2a); `random::public32`, `random::verifier`, `random::challenge`; `host::load_or_create`; `Listener::redirect_uri`.

**Change,** all `pub(crate)` unless said:

- Constants: `NEW_CLIENT = "dynamic_agent_client"`, `AGENT_NAME = "Fusor"`, `RESOURCE = "https://api.openai.com/v1"`, `PLAN_SCOPE = "chatgpt.tokens.use.direct"`, and `SCOPES` and `HOST_ID_PARAM` from the integrator's table. Each carries the comment "to verify on the first live run".
- `enum ClientChoice { New, Pending(String), Account { sub: String, client_id: String } }`.
- A private `struct Attempt { state: String, nonce: String, verifier: SecretString }`. No `Debug`.
- A private `fn authorise_url(endpoints, choice, host_id, redirect_uri, attempt, reconsent: bool) -> String`: the authorisation endpoint with the parameters of "Protocol facts", added with `Url::query_pairs_mut`. `agent_name_hint` only for `New`. `prompt=consent` only when `reconsent`.
- `fn has_plan_scope(scope: &str) -> bool`: true when a whole space-separated word equals `PLAN_SCOPE`.

**Test:**

- `the_authorisation_url_carries_no_token_and_never_reaches_a_log` (spec), first half. For each of the three choices the URL starts with the fake's authorisation endpoint and holds exactly the expected parameter names. `client_id` and `agent_name_hint` are right for the choice. `scope` holds every entry of `SCOPES`, and `SCOPES` has six entries and contains `PLAN_SCOPE`. `code_challenge` is the challenge of the attempt's verifier. The URL holds no `id_token_hint`, no `login_hint`, no `code_verifier`, and not the verifier's text. `prompt` is present only with `reconsent`. The second half is in Task B4.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow`.

**Token safety.** The URL is the one value in this step that is shown to a person and, in step 5, passed to an opener as an argument. So it must hold no secret: the test checks the full list of parameter names, which catches an added hint. The record is not an input to `authorise_url`, so a stored token cannot reach it by construction.

### Task B4: sign-in and re-authorisation

**Files:** `flow.rs`, `fake.rs`.

**Builds on:** everything above; `store::load` (`store.rs:131-159`); `store::lock` (`store.rs:327-329`); `Locked::load` and `write`; `Timestamp::now` and `checked_add` (`crates/fusor-protocol/src/timestamp.rs:37`, `51`).

**Change,** all `pub(crate)`:

- `struct Ctx<'a> { fusor_dir: &'a Path, client: &'a IssuerClient, scanner: &'a Scanner }`.
- `struct Options { switch: bool, reconsent: bool, port: Option<u16> }`.
- `struct SignedIn { email: Option<String>, plan_usage: bool, old_tokens_revoked: Option<bool> }`. The last is `Some` only after a switch that replaced tokens.
- `enum SignInError { Store(StoreError), HostId(HostIdError), Random, Listen(ListenError), Discovery(DiscoveryError), Denied { error: String }, NoClientId, OtherClient, OtherAccount, IdToken(IdTokenError), NoIdToken, Exchange(TokenError), ClientDropped }`: `Debug` and `Display`. The texts follow spec section 8: `OtherAccount` names `--switch`; `Exchange(Refused(InvalidGrant))` says "Sign in again"; `ClientDropped` says "Run `fusor login`"; `Listen(PortBusy)` names the port.
- `async fn sign_in(ctx: &Ctx<'_>, options: &Options, present: impl FnOnce(&str)) -> Result<SignedIn, SignInError>`, and a private `sign_in_within(.., limits: &Limits, now: Timestamp)` that it calls with `Limits::SPEC` and `Timestamp::now()`.

**The steps of `sign_in_within`,** in order:

1. Load the record with the plain `store::load`. An unreadable record is `Store(..)` and nothing else happens (spec 8).
2. Choose the client. Without `switch`: the record's account and its entry in `clients` give `Account`; otherwise a `pending_client` gives `Pending`; otherwise `New`. With `switch`: `Pending` when one is set, else `New`.
3. Load or create the host identifier. Discover the endpoints. Bind the listener: `Port::Given` for a given port; else `Port::Default`, falling back only when the record holds any client ID (D18).
4. Make the attempt: `state`, `nonce`, the verifier (learned as it is made). Build the URL. Call `present` with it, once.
5. Wait for the callback. No lock is held during the wait. `Denied` ends the attempt with the cleaned word.
6. Learn the code under the name `chatgpt sign-in code` (S1). Then check the returned `client_id`: `New` must have one, else `NoClientId`; `Pending` by D15, else `OtherClient`; `Account` must have none or the same, else `OtherClient`. No token request has been made yet.
7. For `New`: take the lock, call `set_pending_client` with the returned ID, release the lock. This happens before the exchange.
8. Exchange the code. `Refused(InvalidClient)`: take the lock and drop the client ID that was sent (the pending one, or the account's entry in `clients`), write, and return `ClientDropped`. Any other failure returns `Exchange(..)`; the pending client stays.
9. A grant with no ID token is `NoIdToken`. Fetch the key set and verify the ID token against the issuer, the client ID used and the attempt's `nonce`. Drop the ID token (S8). On a failure here, revoke the grant's refresh token, best effort (D12), and return `IdToken(..)`.
10. Take the lock and load again. Without `switch`: if the record now has an account that has an entry in `clients`, and its `sub` is not the verified one, release the lock, revoke the grant's refresh token (D12), and return `OtherAccount`. A grant with no refresh token is `Exchange(Malformed)`.
11. Build the new record from the one just loaded: `state` `signed_in`; the account from the claims; `clients[sub]` set to the client ID used, the other entries kept; `pending_client` null; `plan_usage` from `has_plan_scope`; `notice_shown` false (D10); the tokens, with `expires_at` now plus `expires_in`, `refresh_issued_at` now, `earliest_refresh_at` now plus 60 seconds (D9), and `scope` as granted (empty when absent). Write it. Release the lock.
12. With `switch`, when the old record held tokens: revoke the old refresh token with the old account's client ID and report the outcome in `old_tokens_revoked`. Without `switch`, replaced tokens are not revoked (D11).

**Change, `fake.rs`:** `async fn browse(url: &str, answer: Browser)`, which reads `redirect_uri` and `state` from the URL and sends one GET to the callback, as the browser would. `enum Browser { Approve { client_id: Option<&str> }, Deny(&str), WrongState }`. The tests' `present` sends the URL through a channel to a task that calls `browse`.

**Tests,** in `flow.rs`. Each uses a temporary directory, a `FakeIssuer`, a scanner made with `Scanner::empty()`, and `Options { port: Some(0), .. }`:

- `a_first_sign_in_stores_the_tokens_and_learns_them_first`: the result has the fake's email and `plan_usage` true. The record is `signed_in` with the account, `clients[sub]` the returned ID, no pending client, `notice_shown` false, both tokens, and the three times as D9 and step 11 say. The file has mode 0600 and holds no ID token. The scanner redacts the access token, the refresh token, the ID token, the code and the verifier. `host-id` now exists.
- `the_authorisation_url_carries_no_token_and_never_reaches_a_log` (spec), second half: `present` is called exactly once. A sign-in over a `signed_in` record yields a URL that holds neither stored token. For a denied sign-in and a timed-out one, the error's `Display` and `Debug` hold neither the URL, the `state`, the `nonce` nor the challenge. The guard test of Task A6 covers the absence of any print or log call.
- `a_new_client_id_is_kept_when_the_exchange_fails` (spec): a first sign-in whose callback returns `fake-new-client` and whose exchange answers `invalid_grant`. The error is `Exchange(Refused(InvalidGrant))` and its text says "Sign in again". The record is `none` with `pending_client` `fake-new-client` and no tokens. The next attempt's URL has that `client_id` and no `agent_name_hint`. The same holds after a 500. After `invalid_client` the error is `ClientDropped` and the pending client is gone.
- `a_failed_switch_or_first_sign_in_changes_nothing` (spec). The failures: denied; timed out (a 100 ms wait); an ID token with the wrong `nonce`; an exchange answering 500. For a first sign-in from no record: afterwards there is no record, or a `none` record that holds only a pending client. For a switch from a `signed_in` record: the record is equal to the one before but for `pending_client`, and the fake's revocation endpoint received no request for the old refresh token.
- `a_reauthorisation_with_another_client_id_or_account_is_rejected` (spec): over a `signed_in` record, a callback that returns another `client_id` is `OtherClient` and the token endpoint got no request. An ID token for another `sub` is `OtherAccount`; its text names `--switch`; the record's bytes are unchanged; the refused grant's refresh token was sent to revocation; the scanner redacts the refused tokens. The same holds over a `signed_out` record that still names the account.
- `an_id_token_that_fails_its_check_stores_nothing`: a bad signature gives `IdToken(Signature)`; a grant with no ID token gives `NoIdToken`; the record is unchanged in both.
- `a_sign_in_without_the_plan_scope_is_kept_but_disabled` (spec): the grant's scope lacks the plan scope. The result is `Ok` with `plan_usage` false; the record is `signed_in` with `plan_usage` false and its tokens. A scope `chatgpt.tokens.use.directory` does not count. A grant with no `scope` gives `plan_usage` false.
- `an_unreadable_record_stops_sign_in_before_anything_is_shown`: for each unreadable file, the error is `Store(..)`, `present` was never called, and the fake received no request.
- `a_first_sign_in_does_not_fall_back_from_a_busy_port`: tested on the client choice, not on port 1455: a helper `port_for(options, record)` returns `Default { may_fall_back: false }` for no record and for a `none` record with no pending client, `true` once any client ID is held, and `Given` for a given port.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow chatgpt::store`.

**Token safety.** The order is the protection. The verifier is learned at creation. The code is learned before the first check that can fail. The tokens are learned inside `exchange`, before `sign_in` sees them. So every early return in steps 6 to 10 happens with the scanner already knowing every secret made so far. No error variant holds a secret, and the tests read both `Display` and `Debug` of each. Tokens that will not be stored are revoked, so a refused sign-in leaves no live token outside the record. The ID token is dropped in step 9. `Attempt`, `Grant` and `Record` have no `Debug`, so they cannot be printed by a failed assertion. The lock is not held across the browser wait.

### Task B5: the switch

**File:** `flow.rs`. The code is step 2's `switch` branch and step 12 of Task B4; this task adds its tests.

**Tests:**

- `a_switch_stores_the_new_account_then_revokes_the_old_tokens`: over a `signed_in` record for `first`, a switch where `second` signs in. The URL has `client_id=dynamic_agent_client`. The record is `signed_in` for `second`; `clients` holds both accounts' IDs. The revocation endpoint received the old refresh token with `first`'s client ID, after the record was written: the fake's revocation responder reads the record file and finds `second` already stored. `old_tokens_revoked` is `Some(true)`; with the endpoint answering 503 four times it is `Some(false)` and the new sign-in still stands.
- `a_switch_back_to_a_known_account_replaces_its_client_id`: a switch where `first` itself returns stores the new client ID over the old one.
- `a_switch_from_a_signed_out_record_revokes_nothing`: `old_tokens_revoked` is `None`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow`.

**Token safety.** The old tokens are loaded from the record and are learned before the revocation request (S1). The old refresh token travels only in a POST body to the issuer's revocation endpoint.

## 2b verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: credentials::
git diff --stat -- Cargo.toml Cargo.lock crates/fusor-code/Cargo.toml crates/fusor-policy
```

The last command prints nothing.

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full; any `chatgpt::` test the sandbox could not run for want of a loopback socket, listed by name.

## 2b: how the reviewer checks it

1. The integrator's table is filled, and `SCOPES`, `HOST_ID_PARAM` and every protocol constant carry "to verify on the first live run".
2. In `token.rs`, `learn` is called on all three tokens inside `request`, before the function returns and before any `?` that follows the parse. Move the three calls below the return for a moment: `an_exchange_sends_the_form_and_learns_every_token_before_returning` fails.
3. `Grant`, `Attempt`, `Callback` and `Claims` have no `Debug`. No variant of `TokenError` or `SignInError` holds a body, a URL, a query or a `reqwest::Error`.
4. In `sign_in_within`: the code is learned before the client-ID check; `set_pending_client` runs before `exchange`; the record is loaded again under the lock before the write; no lock is held across `wait`, `exchange`, `fetch_keys` or `revoke`.
5. `authorise_url` does not take the record or a token as an input.
6. A re-authorisation revokes nothing it replaces; a switch revokes only after the write (D11).
7. The five spec tests of this part exist under their names in `flow.rs`.
8. The two guard tests of 2a still pass and now also cover `flow.rs` and `token.rs`.
9. No manifest, lock or policy change. Nothing outside tests calls the module.
10. Nothing under "Out of scope" appears in the diff.

---

# Part 2c: refresh and sign-out

**Base:** `main` after 2b merges. Before starting, check that `REFRESH_REFUSALS` in the integrator's table is filled.

## 2c files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/store.rs` | Add `Locked::end_if_holds`. One new test. |
| `crates/fusor-code/src/chatgpt/token.rs` | Add `refresh_grant`. |
| `crates/fusor-code/src/chatgpt/refresh.rs` | New. `refresh`. |
| `crates/fusor-code/src/chatgpt/flow.rs` | Add `sign_out`. |
| `crates/fusor-code/src/chatgpt/fake.rs` | A token answer that runs a closure first; a delayed answer. |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `refresh`. |

No manifest or lock change.

## 2c tasks

### Task C1: ending a sign-in only if it still holds the refused token

**File:** `store.rs`.

**Change.** `Locked::end_if_holds(&self, refused_refresh_token: &str, drop_client: bool) -> Result<bool, StoreError>`: load under the lock. If the record is `signed_in` and its refresh token equals the refused one, set `state` to `ended` and `tokens` to null; when `drop_client`, also remove the account's entry from `clients`; write; return true. Otherwise write nothing and return false. `account`, `pending_client`, `plan_usage` and `notice_shown` are kept.

**Test:** `a_sign_in_is_ended_only_while_it_still_holds_the_refused_token`: over a `signed_in` record, the refused token ends it and the file holds neither token. Another token returns false and the bytes are unchanged. So do a `signed_out` record, a `none` record and no record. With `drop_client` the account's client ID is gone and another account's stays.

**Run:** `cargo test --locked -p fusor-code --bin fusor chatgpt::store`.

**Token safety.** The refused token is compared, never formatted. The function's error is `StoreError`, which holds no content (`store.rs:79-86`).

### Task C2: refresh

**Files:** `token.rs`, `refresh.rs`, `fake.rs`.

**Builds on:** `token::request` (2b); `store::load`, `store::lock`, `StoreError::is_transient` (`store.rs:89-91`); `Timestamp` ordering and arithmetic (`timestamp.rs:51`, `120-133`).

**Change, `token.rs`:** `const REFRESH_REFUSALS` from the integrator's table. `async fn refresh_grant(client, scanner, refresh_token: &SecretString, client_id: &str) -> Result<Grant, TokenError>`: the refresh row of "Protocol facts". It sends no `scope`. `fn ends_sign_in(&Refusal) -> bool` is true for `InvalidClient` and for a code in `REFRESH_REFUSALS`.

**Change, `refresh.rs`,** all `pub(crate)`:

- `enum Why<'a> { Due, Rejected(&'a str) }`. `Rejected` holds the access token that just got a 401; step 3 uses it.
- `struct Access { token: SecretString, expires_at: Timestamp }`. No `Debug`.
- `enum Ended { NotSignedIn, OtherAccount, Refused, ClientDropped, PlanUsageWithdrawn }`.
- `enum RefreshError { Ended(Ended), Transient, Store(StoreError) }`: `Debug` and `Display`. A lock timeout becomes `Transient`. Step 3 maps `Ended` to `sign_in_ended`; this step defines no error class.
- `async fn refresh(ctx: &Ctx<'_>, launch_sub: &str, why: Why<'_>) -> Result<Access, RefreshError>`, and a private `refresh_at(.., now: Timestamp)`.

**The steps of `refresh_at`:**

1. Plain load. No record, a state other than `signed_in`, or `plan_usage` false: `Ended(NotSignedIn)`. Another account: `Ended(OtherAccount)`. An unreadable record: `Store(..)`. No request is made and nothing is written in any of these.
2. Learn both stored tokens (S1).
3. Decide whether a refresh is wanted. For `Due`: `expires_at` is under five minutes after `now`, and `earliest_refresh_at` is not after `now`. For `Rejected(t)`: the stored access token equals `t`. If not wanted, return the stored access token.
4. Discover the endpoints, before the lock (D19). A failure is `Transient`.
5. Take the lock on a blocking task (D21). Load again under the lock and repeat steps 1 to 3 on what is there now. If a refresh is no longer wanted, another process has done it: return that token and make no request.
6. Call `refresh_grant` with the stored refresh token and the account's client ID, still holding the lock.
7. On a grant: the new tokens are already learned. The new record keeps everything but the tokens and `plan_usage`. The refresh token is the new one, or the old one when the answer has none. The scope is the new one, or the old one when the answer has none. The three times are set as in sign-in (D9). `plan_usage` is `has_plan_scope` of that scope. Write. If `plan_usage` is now false, return `Ended(PlanUsageWithdrawn)`; the tokens stay stored. Otherwise return the new access token.
8. On a refusal for which `ends_sign_in` is true: call `end_if_holds` with the refresh token that was sent, and `drop_client` true for `invalid_client`. Return `Ended(ClientDropped)` or `Ended(Refused)`.
9. On anything else: write nothing and return `Transient`. This covers a timeout, a network error, a redirect, a 5xx, a body that is not a grant, and any other code, `subscription_sharing_usage_unavailable` included.

**Change, `fake.rs`:** `token_answer_after(closure, ResponseTemplate)`, which runs the closure when the request arrives and then answers; `token_answer_delayed(Duration, ResponseTemplate)`.

**Tests,** in `refresh.rs`. Records are planted through `Locked::write`. `now` is passed in, so no test sleeps to make a token due:

- `a_token_not_yet_due_is_returned_with_no_request`: six minutes left; and under five minutes left but `earliest_refresh_at` in the future. The fake received nothing. The stored tokens are redacted by the scanner afterwards.
- `a_refresh_rotates_the_token_and_learns_it_before_writing`: the form sent has `grant_type`, `refresh_token` and `client_id`, and no `scope`. The record holds the new pair and new times; `notice_shown` and `clients` are unchanged. The scanner redacts the new pair. An answer with no `refresh_token` keeps the old one.
- `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out` (spec). (a) `invalid_grant`: `Ended(Refused)`; the record is `ended` with no tokens and still has its client ID. (b) `invalid_client`: `Ended(ClientDropped)`; the client ID is gone. (c) The fake's closure replaces the record file with a `signed_out` record, written as plain JSON, and then answers `invalid_grant`: the result is `Ended(Refused)` and the file's bytes are the `signed_out` ones. (d) The closure replaces it with a `signed_in` record holding another refresh token: that record is untouched.
- `an_unknown_refresh_error_clears_nothing` (spec): a 500; a 400 with `error: "something_new"`; a 503 with `subscription_sharing_usage_unavailable`; a 200 that is not JSON; a 302; an answer delayed past the client's timeout (a client built for the test with a 200 ms timeout through a test-only constructor in `issuer.rs`'s tests module); and a lock held by another guard, with a short wait passed to a private `refresh_within`. Each is `Transient` and the file's bytes are unchanged.
- `two_processes_refreshing_make_one_refresh_request` (spec): two tasks call `refresh_at` at once on the same directory, each with its own `IssuerClient`, as two processes would. The lock is per open file (step 1, Task 3), so the two calls exclude each other. The fake delays its answer by 200 ms. The token endpoint received exactly one request. Both calls return the same new access token. Then `Why::Rejected` with the old access token returns the new one and makes no request; `Why::Rejected` with the new one makes one.
- `a_refresh_that_loses_the_plan_scope_disables_plan_usage`: the result is `Ended(PlanUsageWithdrawn)`; the record is `signed_in` with `plan_usage` false and the new tokens. A later `refresh` is `Ended(NotSignedIn)` with no request.
- `a_record_not_signed_in_for_the_launch_account_makes_no_request`: `signed_out`, `ended`, `none`, no record, and `signed_in` for another `sub`. The fake received nothing; the bytes are unchanged.
- `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed` (spec). (a) A record whose `issuer` is another host: `refresh` is `Store(ForeignIssuer)` and no server got a request. (b) The token endpoint answers 302 to a second mock server: `Transient`; the second server got no request; the record is unchanged. (c) A discovery document whose token endpoint is on the second server: `Transient`; the second server got no request. (d) The same three for `sign_out` and the revocation endpoint, once Task C3 is in: in (b) and (c) the tokens are still removed and the result says revocation failed.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::refresh chatgpt::token`.

**Token safety.** Stored tokens are learned in step 2, before the first request, and again after the re-read in step 5. New tokens are learned inside `token::request`. The refresh token travels only in a POST body, only to a URL that passed `owns`, through a client that follows no redirect. `Access` has no `Debug`. `RefreshError` holds no token. A refused refresh cannot erase a sign-out or a newer sign-in, so it cannot strand a live token outside a `signed_in` record.

### Task C3: sign-out

**File:** `flow.rs`.

**Builds on:** `token::revoke` (2b); `Locked::sign_out` (`store.rs:409-420`), which returns the tokens it removed so the caller can compare them with the ones it revoked.

**Change.**

- `enum SignOut { NoSignIn, Removed { revoked: Option<bool> } }`. `revoked` is `None` when the record held no tokens (an `ended` sign-in).
- `async fn sign_out(ctx: &Ctx<'_>) -> Result<SignOut, StoreError>`:
  1. Plain load. An unreadable record is returned as its error; nothing is revoked or written (spec 8). No record or a `none` record: `NoSignIn`.
  2. If it holds tokens: learn them, then revoke the refresh token with the account's client ID. A missing client ID or a failed discovery counts as not revoked. No lock is held.
  3. Take the lock and call `Locked::sign_out`. Either way the tokens are now removed.
  4. If the removed refresh token is not the one revoked in step 2, a refresh ran in between: learn the removed tokens and revoke that refresh token too. `revoked` is true only when the token that was removed was revoked.

**Tests:**

- `sign_out_revokes_then_removes_and_says_which`: over a `signed_in` record: the revocation form holds the refresh token, the hint and the client ID; the record is `signed_out` with no tokens, with `clients` and the account kept; `host-id` is unchanged; the result is `Removed { revoked: Some(true) }`. With revocation answering 503 four times the record is the same and the result is `Some(false)`. Over an `ended` record: `Removed { revoked: None }` and no request. Over no record: `NoSignIn`.
- `a_token_rotated_during_sign_out_is_revoked_too`: the fake's revocation closure writes a record with a new refresh token before answering. Both refresh tokens reached the revocation endpoint, and the record ends `signed_out`.
- `sign_out_refuses_an_unreadable_record_and_revokes_nothing`: for each unreadable file, the error is returned, the bytes are unchanged, and the fake received nothing.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow chatgpt::refresh`.

**Token safety.** The tokens are learned before the revocation request. The result holds only booleans. The tokens that `Locked::sign_out` returns are compared and dropped. Removal does not wait on the network: a failed revocation still clears the file.

## 2c verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: credentials::
git diff --stat -- Cargo.toml Cargo.lock crates/fusor-code/Cargo.toml crates/fusor-policy
```

The last command prints nothing.

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full; any `chatgpt::` test the sandbox could not run for want of a loopback socket, listed by name. After 2c merges, the first live run by the owner settles every row of "Protocol facts"; that run needs the commands of step 5.

## 2c: how the reviewer checks it

1. `REFRESH_REFUSALS` matches the integrator's table and is the only list that can end a sign-in, with `invalid_client`.
2. In `refresh_at`: discovery comes before the lock; the record is loaded again under the lock; the lock is held across the one refresh request and nothing else on the network; a transient path writes nothing.
3. Comment out the re-read in step 5: `two_processes_refreshing_make_one_refresh_request` fails with two requests. Restore it.
4. `end_if_holds` is the only code that writes `ended`. Case (c) of `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out` leaves the `signed_out` bytes in place.
5. `refresh` and `sign_out` take `&Ctx`, so they can reach only the issuer their `IssuerClient` was built with; neither reads a URL from the record.
6. `Access` has no `Debug`. `RefreshError` and `SignOut` hold no token.
7. `sign_out` removes the tokens whether or not revocation succeeded, and writes nothing over an unreadable record.
8. The four spec tests of this part exist under their names in `refresh.rs`. With 2a and 2b, all fourteen step 2 tests of the spec now exist.
9. The two guard tests still pass and cover `refresh.rs`. No manifest, lock or policy change. `fusor --help` is unchanged.
10. Nothing under "Out of scope" appears in the diff.

---

## Out of scope for all of step 2

Do not start any of this. Each belongs to a later step.

- Any change to `crates/fusor-policy`. It is frozen; step 2 has no approved edit there.
- `fusor login`, `fusor logout`, their flags, and any change to `main.rs`, `setup.rs`, `launch.rs` or `headless.rs`. Removing the dead-code allowance on `mod chatgpt;`.
- The system opener, and anything that starts a process.
- The `test-rig` gate for whole-program tests, and any environment variable.
- The provider: `OpenAiAuth`, the token source and its in-process mutex, the 401 retry, the request body under plan access, the model list, `chatgpt-models.json`. Any change to `fusor-provider`.
- The error classes `sign_in_ended` and `plan_limit`, and any change to `ErrorClass` (`crates/fusor-protocol/src/event.rs:32-42`).
- Which access a launch uses, the launch stops, the destinations line, the notice, `notice_shown` being set to true.
- `--status` and its "about" expiry line.
- Cost, the prompts, the settings key, the schema bump.
- README, `SECURITY.md`, `docs/headless.md` and the changelog: nothing a person can reach changes.
- Any change to `fusor-secrets`, `fusor-git` or `fusor-tools`. Step 2 only calls `Scanner::learn`.
- A cache of endpoints or keys on disk. A device-code flow. A keychain.
- Any real request to an OpenAI host, in a test or by hand.
