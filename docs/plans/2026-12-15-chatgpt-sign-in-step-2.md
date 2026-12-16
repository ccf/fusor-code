# ChatGPT sign-in, step 2: the flow, as a library with no command

**Spec:** `docs/specs/2026-12-15-chatgpt-sign-in.md`, build order step 2, with sections 2, 3, 4, 8 and 9.
**Earlier plan:** `docs/plans/2026-12-15-chatgpt-sign-in-step-1.md`. Its decisions D1 to D13 still hold.
**Base commit:** `b725aa2` on `main`. Every file and line reference below was read at that commit.
**Shape:** five pull requests, 2a to 2e, built in that order. Each builds and passes alone. Each has its own base, files, tasks, tests, commands, limits, out-of-scope list and reviewer list below, so each can be handed to a builder alone.

| Part | What it adds | Tasks | Base | Estimated size, tests included | Needs from the integrator |
|---|---|---|---|---|---|
| 2a | Dependencies, random values, the host identifier, the issuer and discovery, the fake issuer for tests. Nothing here listens or holds a token. | 2a.1, 2a.2, 2a.3 | `b725aa2` | about 850 lines | nothing |
| 2b | The listener, the ID token check, the two guard tests | 2b.1, 2b.2, 2b.3 | `main` after 2a merges | about 1,050 lines | the test key file, if the builder cannot make it |
| 2c | Writing the pending client, the token endpoint, revocation, ending a sign-in in the record | 2c.1, 2c.2, 2c.3 | `main` after 2b merges | about 715 lines | nothing |
| 2d | The authorisation URL, sign-in and switch | 2d.1, 2d.2, 2d.3 | `main` after 2c merges | about 1,200 lines | nothing; cells 1 and 2 (`SCOPES`, `HOST_ID_PARAM`) are filled |
| 2e | Refresh and sign-out | 2e.2, 2e.3 | `main` after 2d merges | about 1,285 lines | nothing; cell 3 (`REFRESH_REFUSALS`) is filled |

**Where the sizes come from.** The first draft of this plan had three parts and estimated 1,250, 1,150 and 800 lines. The security review found those 30 to 50 per cent low: step 1's `store.rs` alone came to 880 lines against an estimate of 700 to 800. The review's figures are the working figures here: about 1,700 to 1,900 lines for the first part, about 1,600 for the second, and about 1,100 to 1,200 for the third. No pull request should be over about 1,300 changed lines, so the first two parts are each split in two. One task later moved for the same reason: `Locked::end_if_holds` was Task 2e.1 and is now Task 2c.3. It touches only `store.rs`, and without the move 2e came to about 1,370 lines. The numbers 2e.2 and 2e.3 are kept, so there is no Task 2e.1. 2e is still close to the limit. A builder whose part passes 1,300 changed lines stops and reports; the builder does not trim tests to fit.

**The seams.** 2a has no socket of its own and no token. 2b receives the callback and checks the ID token, and adds the tests that guard the whole module. 2c talks to the token endpoint, and adds two record writes that later parts call. 2d joins them into a sign-in. 2e renews and removes tokens.

**Where each spec test lives.** The spec names fourteen tests for step 2. Each is placed exactly once.

| Spec test | Part | Task | File |
|---|---|---|---|
| `a_callback_with_the_wrong_state_gets_400_and_the_wait_continues` | 2b | 2b.1 | `listener.rs` |
| `the_listener_binds_loopback_only_and_refuses_another_host_header` | 2b | 2b.1 | `listener.rs` |
| `a_slow_or_oversized_request_is_dropped_and_a_ninth_connection_waits` | 2b | 2b.1 | `listener.rs` |
| `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused` | 2b | 2b.2 | `idtoken.rs` |
| `a_release_build_has_no_issuer_override` | 2b | 2b.3 | `mod.rs` |
| `the_authorisation_url_carries_no_token_and_never_reaches_a_log` | 2d | 2d.1 and 2d.2 (one test, written in two steps) | `flow.rs` |
| `a_new_client_id_is_kept_when_the_exchange_fails` | 2d | 2d.2 | `flow.rs` |
| `a_failed_switch_or_first_sign_in_changes_nothing` | 2d | 2d.2 | `flow.rs` |
| `a_reauthorisation_with_another_client_id_or_account_is_rejected` | 2d | 2d.2 | `flow.rs` |
| `a_sign_in_without_the_plan_scope_is_kept_but_disabled` | 2d | 2d.2 | `flow.rs` |
| `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out` | 2e | 2e.2 | `refresh.rs` |
| `an_unknown_refresh_error_clears_nothing` | 2e | 2e.2 | `refresh.rs` |
| `two_processes_refreshing_make_one_refresh_request` | 2e | 2e.2 | `refresh.rs` |
| `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed` | 2e | 2e.2 and 2e.3 (one test, written in two steps) | `refresh.rs` |

2a and 2c hold no spec test. Their own tests are listed in their tasks.

> **Execution.** The builder has this plan, the spec and the repository. The builder has no network, cannot commit, cannot run a test that starts a child process, and cannot open a browser. No test in this step does either: every test talks only to servers it starts itself, in its own process, on `127.0.0.1`. If the builder's sandbox refuses even a loopback socket, the builder says so and leaves those tests to the integrator ("verification", in each part).

## Where the protocol values come from

- **"The pages"** are OpenAI's public pages for the sign-in programme: `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages `/sign-in`, `/errors-and-recovery`, `/token-reference` and `/profiles-and-sessions`. A researcher read them on 2026-12-15. The project lead has not re-checked them.
- A value marked **"from OpenAI's pages, read 2026-12-15"** comes from that reading. The researcher's notes name the sign-in page for the scopes. The spec places the authorisation parameters on the sign-in page and the refusal codes on the errors page, and this plan follows it. For every other value the notes name no sub-page, and the text says "the programme's pages".
- The researcher did not read the discovery document or the key set themselves. The pages give no HTTP status for a refresh error. Those, and everything else the pages do not state, stay **"to verify on the first live run"**.
- A builder cannot read the pages and does not need to: every value is written in this plan.

## Spec corrections needed

Each was checked against the code at the base commit. The plan works as written below; the owner may rule otherwise.

1. **The spec does not list the six scopes.** Section 2 says "the six scopes" and names only `chatgpt.tokens.use.direct`. The six, from OpenAI's pages, read 2026-12-15 (the sign-in page, "2. Start authorization"), are in cell 1 of "Needs the integrator first".
2. **The spec does not name the authorisation parameter that carries the host identifier.** It is `ext_agent_host_id`, from OpenAI's pages, read 2026-12-15 (the sign-in page). Cell 2.
3. **The spec does not list the refresh refusal codes.** Section 2 says "the errors page's refusal codes and `invalid_client`". There are six, from OpenAI's pages, read 2026-12-15 (the errors page). Cell 3.
4. **The spec gives no field names for the discovery document, the token request, the token response or the revocation request.** The pages give them, and the table "Protocol facts" lists each with its source. Two change what the first draft of this plan sent and read: both token requests carry `resource`, and the token response carries `earliest_refresh_at`.
5. **Step 2 needs more files than the spec lists.** The spec lists `flow.rs`, `listener.rs` and `idtoken.rs`. This plan adds `random.rs`, `host.rs`, `issuer.rs`, `token.rs`, `refresh.rs`, a test-only `fake.rs` and one test key file. It changes `chatgpt/mod.rs`, `chatgpt/store.rs`, both `Cargo.toml` files and `Cargo.lock`.
6. **"All in the lock file already" is true, and the lock file still changes.** `Cargo.lock` holds `sha2`, `getrandom`, `base64` and `ring`, but `fusor-code` depends on none of them directly today (`crates/fusor-code/Cargo.toml:15-37`). Adding them adds four lines to `fusor-code`'s entry in `Cargo.lock` and downloads nothing. Checked by trial at the base commit, twice. The lock file holds several versions of three of them; "Dependencies" names the one to use.
7. **`Scanner::learn` takes a name.** Section 4 says `learn(value)`. The merged method is `learn(name, value)` (`crates/fusor-secrets/src/lib.rs:172`).
8. **There is no "issuer stored with the tokens" to choose between.** Section 2 says refresh and revocation go "only to the issuer stored with the tokens". The store refuses any record whose `issuer` is not the constant (`store.rs:189-196`) and always writes the constant (`store.rs:302`). So a loaded record's issuer is always `https://auth.openai.com`. This plan sends tokens only to the one `Issuer` value the code holds, and a record with another issuer never loads.
9. **"A failed switch changes nothing" and "`pending_client` is written at once" overlap.** Section 2 says both. This plan reads them together: a failed sign-in or switch leaves `state`, `account`, `clients`, `plan_usage`, `notice_shown` and `tokens` as they were. Only `pending_client` may be set, and a first sign-in may leave a `none` record that holds only it.
10. **Section 9 says the mock is "passed to the library's constructors"; section 2 says a release build has nothing that changes the issuer.** Both hold with the seam in "The issuer seam" below: the constructor that takes a mock exists only in test builds. The `test-rig` gate for whole-program tests (section 9) belongs to step 5, which adds the commands.
11. **`earliest_refresh_at` has no rule.** The spec stores it and tests it but never says how it is set. The token response carries a field of that name, from OpenAI's pages, read 2026-12-15 (the programme's pages). Decision D9 takes it from there.
12. **The spec says `fusor login` "opens the browser".** Step 2 is a library with no command and cannot test a child process. This plan gives the URL to a callback. Step 5 writes the opener (D3).
13. **"Reads no environment variable" is not true of the HTTP client.** The step's own code reads none. The HTTP client reads the standard proxy and certificate variables, as it does for API-key traffic today. Rule S5 and decision D22 say exactly what holds.
14. **The spec does not say that `dynamic_agent_client` is never saved.** The pages say so (from OpenAI's pages, read 2026-12-15, the sign-in page). Task 2d.2, step 6, refuses a callback that returns that text as the issued client ID.

## Needs the integrator first

1. **No crate needs fetching.** Nothing here needs the network for the build. See "Dependencies".
2. **Three protocol values the spec lacks.** The three cells in the "Value" column below are filled, from OpenAI's pages, read 2026-12-15. The project lead has not re-checked them; the first live run confirms them. 2a, 2b and 2c need none of them.

   | # | Constant | Value | Needed before |
   |---|---|---|---|
   | 1 | `SCOPES` in `flow.rs`: the six scopes, in the documented order. | `openid`, `profile`, `email`, `offline_access`, `resource.invoke`, `chatgpt.tokens.use.direct`. Sent as one `scope` value, separated by single spaces, in this order. Source: the sign-in page, "2. Start authorization", the scope row. | 2d, Task 2d.1 |
   | 2 | `HOST_ID_PARAM` in `flow.rs`: the name of the authorisation parameter that carries the host identifier. | `ext_agent_host_id`. Source: the sign-in page. | 2d, Task 2d.1 |
   | 3 | `REFRESH_REFUSALS` in `token.rs`: every token-endpoint error code that means the refresh token is unusable, and so ends a sign-in on refresh. | `invalid_grant`, `invalid_refresh_token`, `token_expired`, `refresh_token_expired`, `refresh_token_invalidated`, `refresh_token_reused`. Source: the errors page. `invalid_client` is not in this list; it is handled apart, as below. | 2e, Task 2e.2 |

   **`invalid_client` is kept as this plan had it.** The errors page says of it only "fix the client configuration". It does not list it among the six codes above.
   - On sign-in (Task 2d.2, step 8): the client ID that was sent is dropped, and the error says "Run `fusor login`", which registers again.
   - On refresh (Task 2e.2, step 8): the sign-in ends, its tokens are removed and the client ID that was sent is dropped.

   Both are what spec section 2 says. Neither contradicts the page: Fusor's only client configuration is the issued client ID, so registering again is the one fix it has. The page does not itself ask for tokens to be removed on `invalid_client`; that is item 3 of "Differences from OpenAI's pages for the lead to rule on".

3. **A throwaway RSA key for the fake issuer,** before 2b, if the builder's sandbox has no `openssl`. It signs test ID tokens only. From the repository root:

   ```sh
   mkdir -p crates/fusor-code/src/chatgpt/testdata
   openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -pkeyopt rsa_keygen_pubexp:65537 \
     | openssl pkcs8 -topk8 -nocrypt -outform der \
     > crates/fusor-code/src/chatgpt/testdata/fake-issuer-rsa.der
   ```

   The review made a key with this exact command and confirmed that the calls in "Dependencies" load it, sign with it and verify the result.

   The file is binary. It is not a secret name to the commit capture: `der` is not in `SECRET_EXTENSIONS` (`crates/fusor-git/src/secret.rs:9-11`). The security scan on the pull request reads text patterns; the integrator checks that it stays green.

   The file stays under `src/`, beside the test code that reads it. It is kept out of the published crate: 2a adds `exclude = ["src/chatgpt/testdata/"]` to the `[package]` table of `crates/fusor-code/Cargo.toml`. Only test code reads the file, so a build of the published crate does not need it.

## Protocol facts this step relies on

"Pages" in the source column means from OpenAI's pages, read 2026-12-15, with the page named as "Where the protocol values come from" says. No row has been re-checked by the project lead, and the first live run confirms every one. A row marked **to verify** holds something the pages do not state.

| Fact | Value | Source |
|---|---|---|
| Issuer | `https://auth.openai.com`. The ID token's `iss` must equal the discovered issuer. | spec 2; pages (the programme's pages) |
| Discovery document | `https://auth.openai.com/.well-known/openid-configuration` | spec 2; pages (the programme's pages) |
| Discovery keys | `issuer`, `authorization_endpoint`, `token_endpoint`, `jwks_uri`, `revocation_endpoint` | pages (the programme's pages). The researcher did not read the document itself: **to verify** |
| What discovery is expected to return | authorisation endpoint `https://auth.openai.com/api/accounts/authorize`; token endpoint `https://auth.openai.com/api/accounts/oauth/token`; key set `https://auth.openai.com/.well-known/jwks.json` | pages (the programme's pages). The code holds none of these: each is loaded from discovery and refused unless it is on the issuer's scheme, host and port. That discovery returns these values: **to verify** |
| Revocation endpoint | the discovery document's `revocation_endpoint` | pages (the programme's pages) for the key. Its path is not documented: **to verify** |
| Redirect | `http://127.0.0.1:<port>/auth/callback`. The host and the path are fixed and only the port may vary. Never `localhost`. The exchange sends the same URI. Port 1455 first. | pages (the sign-in page); spec 2 |
| Authorise: fixed parameters | `response_type=code`, `code_challenge_method=S256`, `resource=https://api.openai.com/v1` | pages (the sign-in page) |
| Authorise: client | `client_id=dynamic_agent_client` with `agent_name_hint=Fusor` for a first registration. Afterwards the issued client ID (the pending or the account's), with no `agent_name_hint`. `dynamic_agent_client` is never saved. | pages (the sign-in page); spec 2 |
| Authorise: per attempt | `state`, `nonce`, `code_challenge` (base64url of the SHA-256 of the verifier, no padding), `redirect_uri`, `scope` (cell 1, space-separated), `ext_agent_host_id` (cell 2) | pages (the sign-in page) |
| Authorise: optional | `prompt=consent` on re-consent, with the full scope set. `id_token_hint` and `login_hint` are optional on the page; Fusor never sends either. | pages (the sign-in page); spec 1, 2 |
| Host identifier | `urn:uuid:` and a version-4 UUID, hyphenated, made once and kept. The same value at every sign-in. Kept on sign-out. Opaque: it names no person. | pages (the programme's pages); spec 2 |
| Callback | `state`, then `code` or `error`; `client_id` on a new registration | spec 2. The pages' notes do not cover the callback: **to verify** |
| Code exchange | form POST: `grant_type=authorization_code`, `client_id` (the issued one), `code`, `code_verifier`, `redirect_uri` (the same as in the authorisation), `resource`; no client secret | pages (the programme's pages) |
| Token response | JSON: `access_token`, `refresh_token`, `id_token`, `token_type`, `expires_in`, `scope`, `earliest_refresh_at`. An access token lasts one hour. A refresh token lasts 30 days and is replaced at each refresh. | pages (the programme's pages). That `expires_in` is in seconds is standard. The form of `earliest_refresh_at` and the value of `token_type` are not in the notes: **to verify**. Step 2 does not read `token_type`. |
| Token error | JSON: `error`, a short code | standard: **to verify**. The codes are from the pages (the errors page) |
| Code exchange refused | `invalid_grant`: discard the code and start a fresh authorisation, keeping the issued client ID | pages (the errors page); spec 8 |
| Refresh refused | the six codes of cell 3: remove the tokens and sign in again with the saved client ID. `invalid_client`: "fix the client configuration". A network or server failure removes nothing. | pages (the errors page). No HTTP status is documented for these codes: **to verify** |
| ID token | RS256 only; `kid` required; checks on issuer, audience (equal to the issued client ID), expiry and nonce | pages (the programme's pages); spec 2 |
| ID token claims read | `iss`, `aud`, `exp`, `nonce`, `sub`, `email` | spec 2. `email` is unconfirmed in the spec: **to verify** |
| Key set | JSON `keys`, each with `kty`, `kid`, `n`, `e`, and perhaps `alg` and `use` | standard. The researcher did not read the key set: **to verify** |
| Refresh | form POST: `grant_type=refresh_token`, `client_id` (the issued one), `refresh_token`, `resource`; no `scope` and no client secret; the refresh token rotates, so refreshes are serialised | pages (the programme's pages); spec 2 |
| Revocation | form POST: `token` (the refresh token), `token_type_hint=refresh_token`, `client_id` (the issued one). An empty 200 is success, also for a token that was already invalid. A network failure or a 5xx is retried with backoff. | pages (the programme's pages); spec 2 |
| Plan scope | `chatgpt.tokens.use.direct`. The granted scopes of the token response are checked for it before any plan request. Plan usage is turned back on by a new authorisation with the full scope set and `prompt=consent`. | pages (the sign-in page); spec 2 |

## Differences from OpenAI's pages for the lead to rule on

**Ruled by the lead, 2026-12-15: all seven stand as recommended below.** Items 1, 6 and 7 are checked again on the first live run.

Each is a place where the pages and this plan or the spec part ways, or where the pages are silent on something the plan decides. The plan changed only where the change is the more cautious reading, or where the lead already asked for it.

1. **`earliest_refresh_at` (D9; spec section 2, "Refresh").** The plan said: "`earliest_refresh_at` is the time the tokens were stored plus 60 seconds." The pages list `earliest_refresh_at` among the token response's fields. **Changed, as the lead asked:** the field is used when present, and the old rule is the fall-back. Two points are left to rule on. The notes do not give the field's form, so the plan reads a number of seconds since 1970 or an RFC 3339 time, and treats anything else as absent. And the plan sets no floor: a value sooner than 60 seconds away is stored as given. Recommended: keep both until the first live run shows the real form.
2. **`resource` on the token requests ("Protocol facts", code exchange and refresh rows).** The plan sent `grant_type`, `code`, `redirect_uri`, `client_id` and `code_verifier` on the exchange, and `grant_type`, `refresh_token` and `client_id` on a refresh. The pages list `resource` in both. **Changed:** both now send `resource=https://api.openai.com/v1`. Recommended: keep the change; a request without it does not match the pages.
3. **`invalid_client` on refresh (Task 2e.2, step 8; spec section 2, "Accounts").** The plan ends the sign-in, removes the tokens and drops the client ID. The pages say only "fix the client configuration", and keep the remedy "clear tokens, repeat OAuth with the saved issued client id" for the six refusal codes. So the pages do not ask for the tokens or the client ID to be removed here. **Not changed.** Recommended: keep the plan. A refresh token cannot be used without a client the issuer accepts, and a new registration is the only fix Fusor has. The other reading, to keep the tokens and treat the answer as transient, leaves a sign-in that fails the same way at every refresh.
4. **A returned `dynamic_agent_client` (Task 2d.2, steps 6 and 7).** The plan stored whatever client ID the callback returned for a new registration. The pages say: "never save `dynamic_agent_client`". **Changed, the cautious way:** a returned client ID equal to that text counts as none, the result is `NoClientId`, and nothing is written.
5. **The host identifier's form (spec section 2; Task 2a.2).** The spec uses `urn:uuid:`. The pages list three forms: a key thumbprint (`urn:ietf:params:oauth:jwk-thumbprint:`), "recommended"; `urn:uuid:`, "supported"; and `did:key:`. **Not changed.** Recommended: keep `urn:uuid:`. The pages say possession of the key is not verified, so a thumbprint adds a key to make and keep and proves nothing more.
6. **A first registration on a port other than 1455 (D18; `Port::Given`).** The pages give `http://127.0.0.1:1455/auth/callback` as the example and say "later sign-ins may use another port". They do not say a first registration may. D18 already stops a first registration from falling back. But a given port is bound as given, for a first registration too, as the spec's `--port` says. **Not changed:** this step's tests need a given port. Recommended: step 5 decides whether `--port` is refused on a first registration until the live run settles it.
7. **A refusal code under a status that is not 4xx (Task 2c.2, `request`).** The plan reads a refusal only from a 4xx answer. The pages document no status for the refresh codes. **Not changed:** a refusal code under any other status is transient and removes nothing, which is the cautious side. If the first live run shows another status, the six codes would never end a sign-in until this is corrected.

## Goal

After 2e the repository has, in a module nothing calls yet: a browser sign-in that stores tokens in the step 1 record, a switch of account, a refresh, and a sign-out with revocation. Nothing a person can reach changes. No command, flag, setting or output changes.

## Token safety: the rules for all five parts

Token safety is the point of this step. Each task below repeats what applies to it. A "secret" here is an access token, a refresh token, an ID token, an authorisation code or a PKCE verifier.

- **S1. Learn first.** The function that reads a token response hands the access token, the refresh token and the ID token to `Scanner::learn` as soon as each is found in the answer, before it checks the answer's shape and before it returns. So no caller can use a token the scanner does not know, and a token in a malformed answer is known too. The listener's caller learns the code as soon as the callback returns it. The verifier is learned when it is made. Tokens loaded from the record are learned before any request uses them.
- **S2. No `Debug` on a holder.** A secret in memory is a `secrecy::SecretString` (already used in `crates/fusor-code/src/setup.rs:17`) or a field of the step 1 `Tokens`. A struct that holds one has no `Debug`. So a test takes an error with `.err().unwrap()`, never `unwrap_err()` (step 1, D11).
- **S3. Errors are closed.** Every error type in the module is an enum that implements `Debug`. No variant holds a request line, a query, a URL with a query, a response body, a claim value, an `error_description`, or a `reqwest::Error`. A code from the server is kept only when it is 1 to 64 characters of `a-z`, `0-9` and `_`; anything else becomes the fixed word `unknown`. A token that must outlive a failure travels beside the error, never in it, in a holder that cannot be printed (`token::Leftover`, Task 2c.2).
- **S4. No printing and no deliberate panic.** Code outside tests in `src/chatgpt/` has no `println!`, `eprintln!`, `print!`, `eprint!`, `dbg!`, `tracing::`, `log::`, `.unwrap()`, `.expect(`, `panic!`, `unreachable!`, `todo!`, `unimplemented!` or `assert!` family macro. Untrusted bytes are read with `get`, never by index. A guard test enforces the list (Task 2b.3). In 2a, before that test exists, the reviewer checks the list by hand.
- **S5. Nothing in a process argument, and no environment variable of the step's own.** This step starts no process. It adds no environment variable, and its own code reads none; a guard test enforces both (Task 2b.3). One thing does read the environment: the HTTP client. It honours the standard proxy variables (`HTTPS_PROXY`, `ALL_PROXY`) and the standard certificate variables (`SSL_CERT_FILE`, `SSL_CERT_DIR`), exactly as Fusor's API-key traffic does today. The guard test cannot see that. D22 says what follows from it.
- **S6. The browser URL.** The authorisation URL holds `state`, `nonce` and the challenge, and no secret as defined above. The verifier never enters any URL. Fusor requests the authorisation URL from nowhere; only the browser does.
- **S7. Fixtures.** Test values are plain words such as `fake-access-token`, as in `store.rs:442-443`. Test ID tokens are signed when the test runs. No token-shaped literal and no real account is committed. The one key file signs test tokens only. Every fake secret is at least 8 characters long, the fake's authorisation code included (`fake-code-1`, not `code`): `Scanner::learn` ignores a shorter value (`MIN_KNOWN_LEN`, `crates/fusor-secrets/src/lib.rs:36`), and a test that checks redaction would then fail for the wrong reason.
- **S8. The ID token is discarded.** It is verified, its `sub` and `email` are copied out, and it is dropped. It is never written to the record; the record has no field for it (`store.rs:279-312`).

## The issuer seam

The spec forbids any issuer override in a release build, loopback included. Tests must still reach a fake. The design:

```rust
// crates/fusor-code/src/chatgpt/issuer.rs
pub(crate) struct Issuer {                                 // every field private; no derive
    scheme: &'static str,
    host: String,
    port: u16,
    text: String,
}

impl Issuer {
    pub(crate) fn openai() -> Self                         // "https", "auth.openai.com", 443, store::ISSUER
}

#[cfg(test)]
mod tests {
    impl super::Issuer {
        pub(crate) fn fake(uri: &str) -> Self              // accepts only http://127.0.0.1:<port>
    }
}
```

- **`Issuer` holds no parsed URL.** Parsing a URL can fail, and S4 forbids `.unwrap()` and `.expect(` outside tests. So `openai()` parses nothing: it writes the scheme, the host and the port as constants, and takes the text from `store::ISSUER`. A test checks that the three parts and the text agree. `openai()` cannot fail and has no error path.
- `Issuer` has private fields, so only `issuer.rs` can build one. Outside tests the file builds one in exactly one place, inside `openai()`, which takes no argument.
- `Issuer::fake` is defined inside the file's `#[cfg(test)] mod tests`. A build without `cfg(test)` does not contain it, so a call to it does not compile. `cargo build` and `cargo build --release` never set `cfg(test)`. No feature and no `debug_assertions` gate is involved. `fake` may panic on other text, because it is test code.
- `IssuerClient::new(Issuer)` is the only way to get an HTTP client for sign-in. `Endpoints` has private fields and is built only by `IssuerClient::discover`, which refuses any endpoint that `Issuer::owns` rejects. Every function that sends a secret takes `&IssuerClient` and reads URLs only from its `Endpoints`. No function takes a URL or a host as text.
- `Issuer::owns(&Url)` compares the parts: the URL's scheme equals `scheme`, its host text equals `host`, its port (or the scheme's usual port when none is written) equals `port`, and it has no user name and no password. For `openai()` the scheme is `https`, so the spec's "`https` on the issuer's host" follows.
- `discover` builds the discovery URL from the issuer's text and parses it there. A parse failure is `DiscoveryError::Malformed`.
- The guard test `a_release_build_has_no_issuer_override` (Task 2b.3) reads the module's source. It fails on an environment read, a feature gate, a `debug_assertions` gate, a file or settings read in `issuer.rs`, a second place that builds an `Issuer`, or any trait implemented for `Issuer`.
- Other modules' tests call `Issuer::fake(&server.uri())`. That works because an inherent method may be defined in any module of the crate. The review confirmed both halves: the call compiles crate-wide under test, and fails to compile in an optimised build.

## Dependencies

All four are already compiled into `fusor-code` through other crates (checked with the dependency tree at the base commit). None is fetched.

| Crate | Version in `Cargo.lock` to use | Why | Today |
|---|---|---|---|
| `getrandom` | 0.3.4 | 32 random bytes for `state`, `nonce` and the verifier; 16 for the host identifier. OS random source. | Workspace dependency (`Cargo.toml:34`); used as `getrandom::fill` in `crates/fusor-tools/src/envelope.rs:56`. The lock file also has 0.2.17 and 0.4.3; do not use them. |
| `sha2` | 0.11.1 | The PKCE challenge; the constant-time comparison (D5). | Workspace dependency (`Cargo.toml:66`); used as `Sha256::digest` in `crates/fusor-git/src/user_repo.rs:403`. The lock file also has 0.10.9. |
| `base64` | 0.22.1 | URL-safe, unpadded encoding of random values and the challenge; decoding the ID token's three parts and a key's `n` and `e`. | In the lock file through `reqwest`. New workspace entry. The lock file also has 0.23.1; pin `"0.22.1"` so the resolver keeps the one `reqwest` uses. |
| `ring` | 0.17.14 | RS256 verification: `ring::signature::RsaPublicKeyComponents { n, e }.verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, message, signature)`. In tests only: `ring::rsa::KeyPair::from_pkcs8` and `sign` with `ring::signature::RSA_PKCS1_SHA256` to sign fake ID tokens. Default features (`alloc` is needed for RSA). | In the lock file through `rustls`. New workspace entry. Its licence already passes the licence check, because the crate is already in the graph (`deny.toml`). |

All four are added in 2a, in one manifest edit, so the lock file changes once. `ring` has no caller until 2b. That is allowed: no lint and no CI lane in this repository checks for an unused dependency (checked at the base commit).

Not added, and why:

- **No JWT crate, no browser-opener crate** (spec). **No `uuid` change:** the workspace's `uuid` has only `v7` (`Cargo.toml:81`); the version-4 form is 16 random bytes with six bits set, written by hand.
- **No `subtle`, and not `ring::constant_time`:** `ring` 0.17.14 marks `verify_slices_are_equal` deprecated, and the lint run fails on a deprecation. See D5.
- **No `serde`:** JSON is read through `serde_json::Value`, as step 1 does (step 1, D1).
- **No `hyper` or `httparse` as a direct dependency:** the listener reads one request line and one header by hand (D4).
- **`reqwest`, `url`, `secrecy`, `serde_json`, `time`, `tokio`, `tempfile`, `wiremock`** are already dependencies of `fusor-code` (`crates/fusor-code/Cargo.toml:28-37`, `60-62`). `tokio` gains the features `net` and `io-util` for the listener; that changes no lock entry.

**The manifest edit (Task 2a.1)** and its check, offline:

```sh
cargo metadata --offline --format-version 1 > /dev/null   # rewrites Cargo.lock from the local cache
git diff --stat -- Cargo.lock                             # 4 insertions, 0 deletions
cargo metadata --offline --locked --format-version 1 > /dev/null   # exits 0
```

The four inserted lines are `"base64 0.22.1"`, `"getrandom 0.3.4"`, `"ring"` and `"sha2 0.11.1"` in the `fusor-code` entry. Any other change to `Cargo.lock` is a fault: stop and report.

## Decisions the spec leaves open

- **D1. Five pull requests.** Reason: the size table above, and the limit of about 1,300 changed lines for one pull request.
- **D2. File layout.** One file per concern, listed per part. Reason: each file's secrets and tests can be read alone.
- **D3. The URL goes to a callback; the opener is step 5's.** `sign_in` takes `present: impl FnOnce(&str)` and calls it once with the URL. Reason: step 2 has no command, and an opener is a child process the builder cannot test.
- **D4. The listener parses HTTP by hand.** Reason: it accepts one method, one path and one header; a parser crate would be a new direct dependency.
- **D5. Constant-time comparison is a fold over two SHA-256 digests.** `random::same(a, b)` hashes both and ORs the XOR of the 32 byte pairs. Reason: no new crate, and the time does not depend on where the values differ.
- **D6. Every sign-in request times out at 30 seconds,** the spec's figure for refresh. No request is retried except revocation.
- **D7. Bodies are capped.** A discovery document, a key set and a token response over 64 KiB are refused; an ID token over 16 KiB is refused. They are read in chunks, as `crates/fusor-code/src/update.rs:147-153` does. Reason: nothing from the network is read without a limit.
- **D8. Discovery and the key set are fetched each time and kept in memory only.** An `IssuerClient` keeps its `Endpoints` after the first fetch. Nothing is cached on disk. Reason: the record's schema is closed (step 1, D3).
- **D9. `earliest_refresh_at` comes from the token response; the time the tokens were stored plus 60 seconds is the fall-back.** The token response carries `earliest_refresh_at`, from OpenAI's pages, read 2026-12-15 (the programme's pages). `token::request` reads it into the grant (Task 2c.2). Sign-in and refresh store the grant's value as given. When the field is absent, or cannot be read as a time, they store the time of storing plus 60 seconds.
  - **The field's form is to verify on the first live run.** The notes do not give it. Two forms are read: a JSON number, as whole seconds since the start of 1970, and text, as an RFC 3339 time. Anything else counts as absent. So does a time the record cannot hold.
  - **Every time is read from a clock after the waits, never before them.** Sign-in and refresh take a clock, a function that returns the time, and not a time. `expires_at` and `refresh_issued_at` count from the moment the grant arrives. The fall-back counts from the moment of storing, read under the lock just before the write. A time read before the browser wait, discovery, a lock wait or a request is never used after it (Task 2d.2, "The clock"; Task 2e.2, steps 3, 5 and 7).
  - **A late value cannot lock a session out.** It only delays the refresh that runs before expiry. A refresh after a 401 does not look at this field (Task 2e.2, step 3).
  - Reason: the issuer knows when it will accept a refresh. The fall-back keeps a server that issues very short tokens from making Fusor refresh on every request.
- **D10. `notice_shown` becomes false whenever a sign-in stores tokens.** A refresh keeps it. Reason: the spec shows the notice in "the first chat after a sign-in".
- **D11. A re-authorisation does not revoke the tokens it replaces; a switch does. To verify on the first live run.** Reason: the spec revokes only on a switch, and revoking a refresh token of the same client may end the new grant too. The known cost: after a re-authorisation the replaced refresh token is in no file and is still valid until the issuer expires it. A refresh token lasts 30 days, from OpenAI's pages, read 2026-12-15 (the programme's pages). The security review raised this and left it to the project lead, who ruled to keep it as planned. The first live run checks whether revoking the replaced token leaves the new grant alive; if it does, a later change revokes it.
- **D12. Tokens that will not be stored are revoked, best effort.** After a successful exchange, every return that does not store the grant first sends the grant's refresh token to revocation, with the client ID that was used. That covers: a grant with no ID token; an ID token that fails a check; a sign-in refused for another account; a lock that cannot be taken or a record that cannot be read before the write; and a write that fails. The outcome is ignored. Reason: nothing would ever hold or revoke them otherwise.
  - **A token answer that is not a grant is covered too.** A 200 can hold a usable refresh token and still lack a field a grant needs. `token::request` hands that token back beside `Malformed`, in a `Leftover`: a holder that cannot be printed, copied or read, and can only be sent to revocation (Task 2c.2). `exchange` sends it at once. A refresh sends it after the record lock is released (Task 2e.2, step 9). So the token is revoked, best effort, on both paths.
  - **No revocation request is ever sent while the record lock is held.** A revocation can take four attempts of 30 seconds each, about two minutes. Every other process waits 45 seconds for the lock (`store.rs:24`). A revocation under the lock would make a sign-out fail before it removed the saved tokens. This holds for sign-in, switch, refresh and sign-out.
- **D13. `aud` must be the client ID as a string, or an array with that one entry.** The audience equals the issued client ID, from OpenAI's pages, read 2026-12-15 (the programme's pages). Reason: the strictest reading; a second audience is not expected.
- **D14. `exp` has 60 seconds of leeway.** Reason: clock skew on a person's machine.
- **D15. With a pending client sent, a returned `client_id` is optional and must equal it when present.** Reason: the spec requires one only for a new registration.
- **D16. A malformed `host-id` is an error, never rewritten.** Reason: the spec creates it once, and the programme asks that it be kept: the same value at every sign-in, kept on sign-out, from OpenAI's pages, read 2026-12-15 (the programme's pages). Nothing in this step removes or replaces the file, and `store::forget` does not touch it.
- **D17. `host-id` is written with mode 0600.** Reason: it holds no secret, and nothing else needs to read it.
- **D18. A sign-in that makes a new registration never falls back from port 1455.** Fall-back is keyed on the registration, not on the record: `may_fall_back` is false whenever the client choice is `ClientChoice::New`, and true for `Pending` and `Account`. So a first sign-in, and a `--switch` with no pending client, stop on a busy 1455 and name the port, even when the record already holds other accounts' client IDs. A given port never falls back. Reason: spec section 2 marks as unconfirmed whether a first registration may use another port, and a switch is a first registration. The pages do not settle it: they say only that "later sign-ins may use another port" (from OpenAI's pages, read 2026-12-15, the sign-in page). So it stays to verify on the first live run.
- **D19. The lock is held across the refresh request, not across discovery.** Reason: the lock is what makes two processes send one refresh; discovery first keeps the hold under the 45-second wait (`store.rs:24`). The refresh request, at most 30 seconds (D6), is the only network call made under the lock, in this step. No revocation is (D12).
- **D20. A displayed email is dropped when it is over 254 characters or holds a control character.** Reason: it is printed to a terminal later.
- **D21. Blocking store calls run on a blocking task,** with `tokio::task::spawn_blocking`. Reason: `lock_within` sleeps (`store.rs:353-370`). The only use of `spawn_blocking` in `fusor-code` today is in a test (`update.rs:285`); it shows the call, not a production pattern.
- **D22. Proxy and certificate handling is the HTTP client's default, the same as for Fusor's provider clients today.** Those clients are built with no proxy setting of their own (`crates/fusor-provider/src/openai/mod.rs:73`, and the update check at `update.rs:136-142`). The sign-in client does the same. It makes no call that turns the proxy off. Reason, by the project lead's ruling: a person behind a proxy who can use an API key today must be able to sign in.
  - **What the sign-in trusts.** The client checks the server's certificate for the name `auth.openai.com` against the machine's trust roots. The workspace builds `reqwest` with native roots (`Cargo.toml:50`), and those honour `SSL_CERT_FILE` and `SSL_CERT_DIR`. The client sends its traffic through `HTTPS_PROXY` or `ALL_PROXY` when one is set.
  - **What follows.** Whoever can set both a proxy variable and a certificate variable in Fusor's environment can put a peer of their choice behind the name `auth.openai.com`. That peer would see the authorisation code, the verifier and the refresh token. API-key traffic has the same exposure today. No test in this step can see it, because the guard tests read only this module's source.
  - **What this step does about it.** Nothing more than the above. The sign-in is as trustworthy as the environment Fusor is started in, and the same is true of a key.
- **D23. `host-id` appears whole or not at all.** It is written to a temporary file and then linked to its name, never written in place. Reason: with create-and-write, a second process that loses the race can read an empty file and report `Malformed`.
- **D24. One compile-time read of the version is allowed.** The user agent is `concat!("fusor-code/", env!("CARGO_PKG_VERSION"))`, as `update.rs:18` builds its own. The guard test removes that exact text before it looks for `env!(`. Reason: the version constant in `update.rs` is private, and `env!` reads at build time, not from the running process.

---

# Part 2a: the pieces with no network role of their own

**Base:** `b725aa2`. **Branch:** one, from `main`. **Estimate:** about 850 changed lines. **Needs from the integrator:** nothing.

## 2a files

| File | Change |
|---|---|
| `Cargo.toml` | Two new workspace entries after `caseless` (line 47): `base64 = "0.22.1"` and `ring = "0.17.14"`, each with a one-line comment. |
| `crates/fusor-code/Cargo.toml` | Add `base64`, `getrandom`, `ring`, `sha2` as `.workspace = true`, in alphabetical place. `tokio` (line 35) gains `"io-util"` and `"net"`. In `[package]`, add `exclude = ["src/chatgpt/testdata/"]` with a one-line comment: the directory holds a test key that must not be in the published crate. The directory itself arrives in 2b. |
| `Cargo.lock` | Four lines, by the command in "Dependencies". |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `host`, `issuer`, `random`, and `#[cfg(test)] mod fake;`. |
| `crates/fusor-code/src/chatgpt/random.rs` | New. Random values, base64url, the challenge, the comparison. |
| `crates/fusor-code/src/chatgpt/host.rs` | New. The host identifier. |
| `crates/fusor-code/src/chatgpt/issuer.rs` | New. `Issuer`, `IssuerClient`, `Endpoints`, discovery, bounded GET. |
| `crates/fusor-code/src/chatgpt/fake.rs` | New, test only. The fake issuer, with discovery only. |

`crates/fusor-code/src/main.rs` does not change: `mod chatgpt;` already carries the dead-code allowance (`main.rs:5-6`). `store.rs` does not change in 2a.

**House rule for every new file, in every part:** tests sit in one `#[cfg(test)] mod tests` at the end of the file, as in `store.rs:437-438`. The guard tests of 2b rely on it.

## 2a tasks

Each task, in every part: write the tests first and see them fail, then the code, then run the task's command. "Fails first" means the test does not compile or does not pass before the code is written.

### Task 2a.1: dependencies and the module skeleton

**Change.** The three manifest and lock edits above. In `mod.rs`, after `pub(crate) mod store;` (line 3), the new module lines, each file starting empty but for its module comment.

**Run:** the three commands in "Dependencies", then `cargo build --locked --offline -p fusor-code`.

**Token safety.** Nothing here holds a secret.

### Task 2a.2: random values and the host identifier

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
- `fn load_or_create(fusor_dir: &Path) -> Result<String, HostIdError>`.
  1. Read `host-id`. If it holds a host identifier in the exact form below, with nothing else but one optional final newline, return it. Anything else in the file is `Malformed` (D16).
  2. If the file is missing: create the directory as `lock_within` does. Make 16 random bytes and set the version and variant bits. Write them in the exact form below.

  **The exact form,** from OpenAI's pages, read 2026-12-15 (the programme's pages): a version-4 UUID, generated once, stored hyphenated with the prefix `urn:uuid:`. In full: the nine characters `urn:uuid:`, then 36 characters in groups of 8, 4, 4, 4 and 12 hexadecimal digits joined by hyphens. That is 45 characters, such as `urn:uuid:xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx`. The first digit of the third group is `4`. The first digit of the fourth group is `8`, `9`, `a` or `b`. Lower case is this plan's choice; the pages say only "hyphenated". An upper-case digit in the file is `Malformed`.

  The file is kept for good. Sign-out keeps it (Task 2e.3) and so does forgetting the record. A later import of credentials, if one is ever built, must not overwrite it.
  3. Write the text and a newline to a temporary file in the same directory, named `host-id.` and 16 random hexadecimal characters and `.tmp`, opened with create-new and mode 0600. Sync it.
  4. Link the temporary file to `host-id` with `std::fs::hard_link`. A link does not replace a file that is there. If it fails because `host-id` exists, another process won: read theirs, by step 1.
  5. Remove the temporary file, whichever way step 4 went.

  So `host-id` is never seen empty or half written (D23).

**Tests,** each file's own module:

- `the_challenge_is_the_s256_of_the_verifier`: for the verifier `dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk` the challenge is `E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM` (the worked example of the PKCE standard, RFC 7636 appendix B).
- `random_values_are_43_url_safe_characters_and_differ`: two `public32` values differ, are 43 characters, and decode to 32 bytes. A `verifier` is redacted by the scanner it was given.
- `same_compares_whole_values`: equal, different length, different last byte, both empty.
- `decode_refuses_padding_and_the_standard_alphabet`.
- `the_host_id_is_made_once_and_is_a_version_4_urn`: on an empty directory the value matches the exact form, checked character by character: 45 characters, the prefix `urn:uuid:`, hyphens at the four places, lower-case hexadecimal digits elsewhere, `4` at the version place and one of `8`, `9`, `a`, `b` at the variant place. The file holds that value and one newline, and has mode 0600. A second call returns the same value. After `store::forget` on the directory, the file's bytes are unchanged and a third call returns the same value. The directory is created with mode 0700 when missing. No temporary file is left.
- `a_malformed_host_id_is_an_error_and_is_left_alone`: the file holds other text; the call is `Malformed`; the bytes are unchanged. So is each of these: an empty file; a good UUID with no `urn:uuid:` prefix; a good value in upper case; a UUID with no hyphens; a version-1 UUID; a good value followed by a second line.
- `creators_that_race_all_get_the_same_host_id`: eight threads call `load_or_create` on one empty directory at once. All eight return the same value, none returns an error, and the directory holds `host-id` and no temporary file.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::random chatgpt::host`.

**Token safety.** The verifier is a secret: it is a `SecretString`, learned before return, and `challenge` is the only function that exposes it in 2a. `state` and `nonce` are not secrets (S6). `RandomError` holds nothing. The host identifier is not a secret (spec 4).

### Task 2a.3: the issuer, its client and discovery; the fake issuer

**Files:** `issuer.rs`, `fake.rs`.

**Builds on:** `store::ISSUER` (`store.rs:22`); the client built in `update.rs:136-142` (no redirect, no retry, a user agent, a timeout) and its bounded read (`update.rs:147-153`); the mock-server fixture in `update.rs:192-236` and its redirect test (`update.rs:368-376`).

**Change, `issuer.rs`,** all `pub(crate)`:

- `Issuer`, `Issuer::openai`, `Issuer::owns`, `Issuer::as_str` (the text exactly as in `store::ISSUER`, no final slash), as in "The issuer seam". `Issuer` has no `derive` attribute and no trait implementation. `Issuer::fake` is in the tests module; it panics unless the text is `http://127.0.0.1:` and a port.
- **How struct values are written in this file.** The one `Issuer` value outside tests is written as `Issuer { .. }` inside `openai()`. Every other struct in the file is built by its own name (`IssuerClient { .. }`, `Endpoints { .. }`), never as `Self { .. }`. The guard test of Task 2b.3 counts both spellings, so a stray `Self {` here fails it.
- `const USER_AGENT: &str = concat!("fusor-code/", env!("CARGO_PKG_VERSION"));` (D24).
- `enum HttpError { Timeout, Connect, Redirect, Status(u16), TooLarge, NotJson, Other }`: `Debug`, `Display`, nothing borrowed from `reqwest` (S3). Any 3xx answer is `Redirect`.
- `struct IssuerClient { issuer, http: reqwest::Client, endpoints: tokio::sync::OnceCell<Endpoints> }`. `IssuerClient::new(issuer) -> Result<Self, HttpError>` builds the client with `redirect(Policy::none())`, `retry(reqwest::retry::never())`, a 30-second timeout (D6), the user agent above and `https_only(true)` when the issuer's scheme is `https`. It sets no proxy option (D22).
- `struct Endpoints { authorization, token, jwks, revocation: Url }`, private fields, read through four methods. No constructor but discovery.
- `enum DiscoveryError { Http(HttpError), Malformed, WrongIssuer, ForeignEndpoint { name: &'static str } }`. `ForeignEndpoint` names the key, never the URL it held.
- `async fn discover(&self) -> Result<&Endpoints, DiscoveryError>`: build the discovery URL from `Issuer::as_str` and parse it; a failure is `Malformed`. GET the document once per client (D8). The document's `issuer` must equal `Issuer::as_str` exactly. Each of the four URLs must parse and pass `owns`.
- `async fn get_json(&self, url: &Url) -> Result<Value, HttpError>`, private to the module tree (`pub(super)`): refuses a URL that fails `owns`; bounded by D7.

**Change, `fake.rs`** (test only): `struct FakeIssuer` holding a `wiremock::MockServer`. `FakeIssuer::start()` mounts a discovery document whose endpoints are on the server itself, at the documented paths `/api/accounts/authorize`, `/api/accounts/oauth/token` and `/.well-known/jwks.json`. The real revocation path is not documented; the fake uses `/oauth/revoke`, which is its own choice and appears nowhere outside the fake. Methods: `issuer() -> Issuer`, `client() -> IssuerClient`, `uri()`, `requests_to(path) -> usize`, and `with_discovery(value)` to mount a changed document. 2b adds the key set; 2c, 2d and 2e add the token and revocation endpoints.

**Tests,** in `issuer.rs`:

- `the_real_issuer_owns_only_https_urls_on_its_own_host`: `Issuer::openai().as_str()` equals `store::ISSUER`, and the scheme, `://` and the host of `openai()` joined equal it too, with port 443. `owns` is true for the three documented endpoints of "Protocol facts", and for `https://auth.openai.com:443/api/accounts/oauth/token`. It is false for `http://auth.openai.com/x`, `https://auth.openai.com:8443/x`, `https://auth.openai.com.example.test/x`, `https://example.test/x`, `https://user@auth.openai.com/x`, `https://user:word@auth.openai.com/x`, `https://127.0.0.1/x` and `http://127.0.0.1:1455/x`.
- `discovery_reads_the_four_endpoints_once`: two `discover` calls make one request.
- `an_endpoint_off_the_issuers_host_stops_discovery`: for each of the four keys in turn, the document names a second mock server; the result is `ForeignEndpoint` with that key; the second server got no request; the error's text holds no URL.
- `a_discovery_document_for_another_issuer_is_refused`: `issuer` is another text, or the same with a final slash.
- `discovery_follows_no_redirect_and_caps_the_body`: a 302 to a second server is `Http(Redirect)` and the second server got no request; a 70 KiB body is `Http(TooLarge)`; a 500 is `Http(Status(500))`; text that is not JSON is `Http(NotJson)`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::issuer`.

**Token safety.** No secret exists yet. This task makes the walls the later ones rely on: endpoints only on the issuer's host, no redirect, no error that holds a URL or a body.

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

**Sandbox limits: the builder cannot run these, and leaves them to the integrator:**

- the commit hook (`.githooks/pre-commit`), because the builder cannot commit;
- `cargo test --locked -p fusor-code` in full: its integration tests start the `fusor` binary;
- `cargo deny check`: it may need the network. The graph gains no crate, so it should pass unchanged;
- any `chatgpt::` test the sandbox could not run because it refuses a loopback socket. The builder lists them by name.

## 2a: out of scope

- Everything in "Out of scope for all of step 2" at the end of this plan.
- Everything of 2b to 2e: `listener.rs`, `idtoken.rs`, the key file and the key set in the fake, the guard tests, `token.rs`, `flow.rs`, `refresh.rs`, and any change to `store.rs`.

## 2a: how the reviewer checks it

1. `git diff --stat b725aa2 -- crates/fusor-policy` is empty. `Cargo.lock` has four inserted lines, all in the `fusor-code` entry, and no new `[[package]]`. The manifest has the `exclude` line.
2. `Issuer` has private fields, no `derive`, no trait implementation, and no parsed URL. Outside tests one function builds it, `openai()`, which takes no argument and cannot fail. `Endpoints` has no constructor but discovery. No function in the module takes a URL or host as text, other than `Issuer::fake` in tests.
3. By hand, because the guard tests arrive in 2b: no code outside tests in `random.rs`, `host.rs` or `issuer.rs` uses anything on the list in S4, reads the environment apart from the one `env!("CARGO_PKG_VERSION")`, reads a file in `issuer.rs`, or starts a process.
4. `cargo build --release -p fusor-code` passes, and `grep -rn "Issuer::fake\|mod fake" crates/fusor-code/src` shows only test modules and the one gated line in `mod.rs`.
5. `IssuerClient::new` sets no redirect following, no retry and no proxy option. `get_json` refuses a URL that fails `owns` before it sends anything.
6. `host-id` is written to a temporary file and linked, and the temporary file is removed on both paths.
7. No error type holds a URL, a body or a `reqwest::Error`.
8. `fake.rs` is used only under `cfg(test)`. Nothing outside tests calls the module, and `fusor --help` prints what it printed at the base commit.
9. Nothing under "2a: out of scope" appears in the diff.

---

# Part 2b: the listener, the ID token check and the guard tests

**Base:** `main` after 2a merges. **Estimate:** about 1,050 changed lines. **Needs from the integrator:** the key file of "Needs the integrator first", item 3, if the builder cannot make it.

## 2b files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `idtoken` and `listener`. A `tests` module with the two guard tests. |
| `crates/fusor-code/src/chatgpt/listener.rs` | New. The loopback listener. |
| `crates/fusor-code/src/chatgpt/idtoken.rs` | New. The key set and the ID token check. |
| `crates/fusor-code/src/chatgpt/fake.rs` | The key set, and signing of fake ID tokens. |
| `crates/fusor-code/src/chatgpt/testdata/fake-issuer-rsa.der` | New. The throwaway key. |

No manifest or lock change: the `exclude` line and the four dependencies are in from 2a. `issuer.rs`, `random.rs`, `host.rs` and `store.rs` do not change, unless a guard test of Task 2b.3 finds a fault in one; the builder then reports the fault with the fix.

## 2b tasks

### Task 2b.1: the listener

**File:** `listener.rs`.

**Builds on:** `tokio::net::TcpListener`; `random::same`; `url::form_urlencoded` for the query.

**Change,** all `pub(crate)` unless said:

- `const PORT: u16 = 1455;` and `const PATH: &str = "/auth/callback";`. The redirect's host and path are fixed and only the port may vary, from OpenAI's pages, read 2026-12-15 (the sign-in page).
- `struct Limits { wait, read: Duration, cap: usize, connections: usize }` and `Limits::SPEC`: five minutes, five seconds, 8192 bytes, eight.
- `enum Port { Default { may_fall_back: bool }, Given(u16) }` (D18).
- `enum ListenError { PortBusy { port: u16 }, Io(io::ErrorKind), TimedOut }`: `Debug`, `Display`. `PortBusy` names the port.
- `struct Listener`. `Listener::bind(port: Port) -> Result<Self, ListenError>` binds `127.0.0.1` and the port: 1455, then port 0 only when it may fall back; a given port exactly. `redirect_uri() -> String` is `http://127.0.0.1:<port>/auth/callback`, with the port actually bound. It is the only place the redirect URI is made: the authorisation URL and the code exchange both take this one string, so they cannot differ. The text `localhost` appears nowhere in the file's code. A private `bind_from(first: u16, may_fall_back: bool)` lets a test name another first port.
- `enum Callback { Code { code: SecretString, client_id: Option<String> }, Denied { error: String } }`. No `Debug` (S2). `error` is cleaned as S3 says. `client_id` is kept only when it is 1 to 128 printable ASCII characters with no space; otherwise the request is treated as having none.
- `async fn wait(self, state: &str) -> Result<Callback, ListenError>` calls a private `wait_within(self, state, &Limits)`.

**How a connection is served.** At most `connections` at once: a permit is taken before `accept`, so a ninth connection waits in the kernel's queue. Read until the blank line, the cap, or the read timeout. Over the cap, timed out, or not a well-formed request line: close with no answer. Then, in this order:

1. Method `GET`, path exactly `/auth/callback`, and exactly one `Host` header equal to `127.0.0.1:<port>`: otherwise 404.
2. Exactly one `state` parameter, equal to the expected one by `random::same`: otherwise 400.
3. Exactly one of `code` (not empty) or `error`: otherwise 400.
4. Answer 200, close the listening socket, and return the callback.

After a 404 or a 400 the wait goes on. When `wait` runs out: `TimedOut`. Every answer has `Connection: close`, `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, `Content-Type: text/plain; charset=utf-8` and one of four fixed bodies. The 200 bodies are "Fusor received the sign-in. Return to your terminal." and "The sign-in was not completed. Return to your terminal." Nothing from the request is ever echoed.

**Tests** (the first three are the spec's). Each binds port 0 with `Port::Given(0)` and writes raw requests over `tokio::net::TcpStream`. Every code a test sends is at least 8 characters (S7):

- `a_callback_with_the_wrong_state_gets_400_and_the_wait_continues`: a wrong `state`, a missing one and a doubled one each get 400. A right `state` with neither `code` nor `error` gets 400. Then the right `state` with a code gets 200, and `wait` returns that code and the `client_id` sent with it. A new connection to the port is then refused. No answer body holds any query value. A second run: the right `state` with `error=access_denied` returns `Denied` with that word; with `error` set to text holding a space and a quote it returns `unknown`.
- `the_listener_binds_loopback_only_and_refuses_another_host_header`: the bound address is `127.0.0.1`. `redirect_uri()` is exactly `http://127.0.0.1:`, the bound port and `/auth/callback`, and does not hold `localhost`. Each of these gets 404, though it carries the right `state` and a code, and the wait goes on: `Host: localhost:<port>`, `Host: 127.0.0.1:<other port>`, `Host: 127.0.0.1` with no port, no `Host`, two `Host` headers, `POST`, the path `/auth/callback/` and the path `/`. Then a correct request ends the wait.
- `a_slow_or_oversized_request_is_dropped_and_a_ninth_connection_waits`: with a 200 ms read limit, a connection that sends half a request line is closed with no bytes sent back; so is one that sends 9 KiB with no blank line. Then, with a 5-second read limit: open eight connections that send nothing; send a correct callback on a ninth; no answer comes within 200 ms; close one of the eight; the ninth gets 200 and `wait` returns.
- `the_wait_ends_after_its_limit`: with a 100 ms wait, `TimedOut`.
- `a_busy_first_port_stops_or_falls_back_as_told`: hold a port with a plain listener. `bind_from(port, false)` is `PortBusy` and its text holds the number. `bind_from(port, true)` binds another port. `Limits::SPEC` holds the spec's four figures and `PORT` is 1455.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::listener`.

**Token safety.** The request line holds the code. It is read into a buffer that is dropped when the connection ends, and no error variant can hold it (S3). `Callback` has no `Debug`. The code leaves the listener only inside a `SecretString`. The answers are fixed text, so a code cannot be reflected into a page. The `Host` check stops another site's page from delivering a callback through a name that resolves to loopback. The listener closes after the one good callback, so a `state` is used once.

### Task 2b.2: the key set and the ID token check

**Files:** `idtoken.rs`, `fake.rs`.

**Builds on:** `IssuerClient::discover` and `get_json` (Task 2a.3); `random::decode` and `random::same`; `fusor_protocol::Timestamp::timestamp_millis` (`crates/fusor-protocol/src/timestamp.rs:46`).

**Change, `idtoken.rs`,** all `pub(crate)`:

- `struct KeySet` (private fields): the RSA keys by `kid`, each as `n` and `e` bytes. `KeySet::parse(&Value) -> Option<KeySet>` keeps a key only when `kty` is `RSA`, `kid` is a string, `n` and `e` decode, `alg` is absent or `RS256`, and `use` is absent or `sig`.
- `async fn fetch_keys(client: &IssuerClient) -> Result<KeySet, IdTokenError>`: GET the discovered key-set URL (D8).
- `struct Expected<'a> { issuer: &'a Issuer, client_id: &'a str, nonce: &'a str }`.
- `struct Claims { sub: String, email: Option<String> }`. No `Debug`.
- `enum IdTokenError { Keys(HttpError), KeysMalformed, TooLarge, Malformed, Algorithm, UnknownKey, Signature, Issuer, Audience, Expired, Nonce, Subject }`: `Debug` and `Display`. Each names the check that failed and holds no claim (S3).
- `fn verify(id_token: &SecretString, keys: &KeySet, expected: &Expected, now: Timestamp) -> Result<Claims, IdTokenError>`, in this order: size (D7); exactly three parts that decode; a header that is a JSON object with `alg` exactly `RS256` (so `none` and `HS256` are refused); a string `kid` in the header that names a key in the set (a header with no `kid` is `UnknownKey`, since RS256 is the only algorithm and `kid` is required, from OpenAI's pages, read 2026-12-15, the programme's pages); the signature over the first two parts as sent, by the `ring` call in "Dependencies"; then the claims: `iss` equals `Issuer::as_str`; `aud` by D13; `exp` is a number later than `now` less 60 seconds (D14); `nonce` equals the expected one by `random::same`; `sub` is a string that is not empty; `email` is kept when it is a string that passes D20. No claim is read before the signature passes.

**Change, `fake.rs`:** create the key file if it is not there ("Needs the integrator first", item 3). Load the key with `include_bytes!("testdata/fake-issuer-rsa.der")`. `FakeIssuer::start` also mounts the key set, with `n` and `e` taken from the key pair's public half (`ring::rsa::PublicKeyComponents::<Vec<u8>>::from(key_pair.public())`), under the `kid` `fake-key`. Add `fn id_token(&self, claims: Value) -> String`, which signs with that key, and `fn id_token_with(&self, header: Value, claims: Value) -> String` for the refusals.

**Tests,** in `idtoken.rs`:

- `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused` (spec). A good token first: `verify` returns its `sub` and `email`. Then one change at a time, each giving the named variant: one byte of the signature flipped (`Signature`); the payload replaced with another and the old signature kept (`Signature`); `alg` `none` with an empty signature, and `alg` `HS256` (`Algorithm`); a `kid` not in the set, and a header with no `kid` (`UnknownKey`); another `nonce` (`Nonce`); `aud` another client, and `aud` an array of two (`Audience`); `iss` another issuer (`Issuer`); `exp` two minutes ago (`Expired`), while `exp` thirty seconds ago passes; no `sub` (`Subject`); two parts, and 20 KiB (`Malformed`, `TooLarge`). For each refusal, the error's `Display` and `Debug` text hold no part of the token and no claim value.
- `an_email_that_is_missing_or_unprintable_is_dropped_not_refused` (D20).
- `the_key_set_keeps_only_rsa_signing_keys_and_is_fetched_from_the_issuer`: a set with an EC key, an RSA key marked `use: enc` and a good key keeps one. `fetch_keys` against the fake returns a set that verifies a fake token. A key-set URL that redirects is `Keys(Redirect)`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::idtoken`.

**Token safety.** The ID token arrives as a `SecretString` and `verify` only borrows it; `token::request` (2c) learns it before 2d calls `verify` (S1), and 2d drops it after (S8). `Claims` has no `Debug`. No error holds a claim, so a hostile token cannot place text in a message. Decoding uses checked reads, so a short or odd token cannot panic (S4).

### Task 2b.3: the two guard tests

**File:** `chatgpt/mod.rs`, in a `tests` module.

Both tests read every `.rs` file in `src/chatgpt/` at run time, from `concat!(env!("CARGO_MANIFEST_DIR"), "/src/chatgpt")`, and skip `fake.rs`. The "code part" of a file is the text before its last `#[cfg(test)]` line that is followed by `mod tests`. Before any search, the exact text `env!("CARGO_PKG_VERSION")` is removed from each code part (D24). The tests cover files added in 2c, 2d and 2e without change.

- `a_release_build_has_no_issuer_override` (spec). Asserts:
  - no file's code part contains `env::var`, `env::vars`, `env!(`, `option_env!`, `debug_assertions` or `feature =`;
  - `#[cfg(test)]` appears in a code part only in `mod.rs`, once, on the line before `mod fake;`;
  - **one place builds an `Issuer`.** In the code part of `issuer.rs`, count every `Self {` and every `Issuer {`, leaving out those that directly follow `->`, `-> &`, `struct` or `impl`. Those are a return type, the definition and the `impl` block. The count is exactly one. A pattern such as `let Issuer { .. } = ..` counts too, so the file reads fields by name instead. That one is on a line after `pub(crate) fn openai() -> Self {` and before the next line that contains `fn `;
  - **nothing else can make one.** The code part of `issuer.rs` does not contain `for Issuer`, and the line before `pub(crate) struct Issuer` is not an attribute. So there is no `From`, `FromStr`, `Default`, `Clone` or decoding implementation;
  - **no file or settings read in `issuer.rs`.** Its code part contains none of `fs::`, `File`, `read_to_string`, `include_str!`, `include_bytes!`, `settings` or `Settings`. Comments are searched too, so the file's comments avoid those words;
  - `Issuer::openai().as_str()` is `https://auth.openai.com` and equals `store::ISSUER`;
  - the text `http://` appears in a code part only in `listener.rs`;
  - `Issuer::fake` is absent from every code part.

  The count is by struct literal, not by return type, on purpose. The first draft counted lines with `-> Self` or `-> Issuer`. The review showed that a constructor returning `Result<Self, ()>`, `Option<Self>`, or an `impl From<Url> for Issuer` passes that check. With private fields, any new way to make an `Issuer` must write a struct literal or implement a trait, and the test now counts both.
- `the_sign_in_code_never_prints_and_has_no_deliberate_panic`. Asserts that no code part contains any entry of the list in S4, or `Command::new`, or `process::`. `store.rs` is included and passes today.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::tests`. To see each fail first, add one of these to `issuer.rs` for a moment, watch the test fail, and remove it: `pub(crate) fn other(u: &str) -> Option<Self>` with a body that builds an `Issuer`; `impl From<&str> for Issuer`; an `eprintln!`.

**Token safety.** These tests are what holds S4, S5 and the issuer seam in place for every later part.

## 2b verification

**The builder runs,** from the repository root. Add `--offline` to each if the sandbox needs it.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: credentials::
git diff --stat -- Cargo.toml Cargo.lock crates/fusor-code/Cargo.toml crates/fusor-policy
cargo package --list --offline --allow-dirty -p fusor-code | grep testdata
```

The seventh command prints nothing. The last prints nothing either: the key file is not in the published crate.

**Sandbox limits: the builder cannot run these, and leaves them to the integrator:**

- the commit hook;
- `cargo test --locked -p fusor-code` in full;
- the `cargo package` line, if the sandbox refuses it;
- any `chatgpt::` test the sandbox could not run for want of a loopback socket, listed by name. Every listener test needs one.

## 2b: out of scope

- Everything in "Out of scope for all of step 2" at the end of this plan.
- Everything of 2c to 2e: `token.rs`, `flow.rs`, `refresh.rs`, any change to `store.rs`, the token and revocation endpoints of the fake.
- Any change to the manifests or the lock file.

## 2b: how the reviewer checks it

1. Add `pub(crate) fn other(u: &str) -> Option<Self>`, with a body that builds an `Issuer`, to `impl Issuer` and run `cargo test -p fusor-code --bin fusor a_release_build_has_no_issuer_override`: it fails. Remove it. Do the same with `impl From<&str> for Issuer`: it fails. Remove it.
2. `cargo build --release -p fusor-code` passes, and `grep -rn "Issuer::fake\|mod fake" crates/fusor-code/src` shows only test modules and the one gated line in `mod.rs`.
3. The listener binds `127.0.0.1` by address, never by name. The four answer bodies are constants. No error variant in `listener.rs` holds a string from the request.
4. The listener checks `Host` exactly, checks `state` before `code` or `error`, takes one good callback and then closes.
5. `Callback` and `Claims` have no `Debug`. `verify` checks the signature before it reads a claim, and refuses any `alg` but `RS256` before it looks up a key.
6. The five spec tests of this part exist under their names: three in `listener.rs`, one in `idtoken.rs`, one in `mod.rs`.
7. `fake.rs` and the key file are used only under `cfg(test)`. The key file is binary, no private key appears as text anywhere, and the key file is not in the output of `cargo package --list`.
8. No manifest, lock or policy change. Nothing outside tests calls the module, and `fusor --help` is unchanged.
9. Nothing under "2b: out of scope" appears in the diff.

---

# Part 2c: the pending client, the token endpoint and revocation

**Base:** `main` after 2b merges. **Estimate:** about 715 changed lines. **Needs from the integrator:** nothing.

## 2c files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/store.rs` | Add `Locked::set_pending_client` and `Locked::end_if_holds`. Two new tests. |
| `crates/fusor-code/src/chatgpt/issuer.rs` | Add `IssuerClient::post_form`. |
| `crates/fusor-code/src/chatgpt/token.rs` | New. The token endpoint, its response and errors; revocation; the holder for a leftover refresh token. |
| `crates/fusor-code/src/chatgpt/fake.rs` | The token and revocation endpoints. |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `token`. |

No manifest or lock change.

## 2c tasks

### Task 2c.1: writing the pending client

**File:** `store.rs`.

**Builds on:** `Locked::load` (`store.rs:375-378`), `Locked::write` (`store.rs:380-397`), `Record` (`store.rs:68-76`).

**Change.** `Locked::set_pending_client(&self, client_id: &str) -> Result<(), StoreError>`: load under the lock. With no record, write a `none` record that holds only the pending client. With a record, set `pending_client` and write; `state`, `account`, `clients`, `plan_usage`, `notice_shown` and `tokens` do not change. An unreadable record is returned as its error, as `write` already ensures.

**Test:** `a_pending_client_is_written_without_touching_the_sign_in`: on an empty directory the result is a `none` record with the client. Over a `signed_in` record, the record is equal but for `pending_client`. Over each unreadable file of `unreadable()` (`store.rs:495-514`), the error is returned and the bytes are unchanged.

**Run:** `cargo test --locked -p fusor-code --bin fusor chatgpt::store`.

**Token safety.** The record's tokens pass through memory in a `Record`, which has no `Debug`. A client ID is not a secret.

### Task 2c.2: the token endpoint and revocation

**Files:** `issuer.rs`, `token.rs`, `fake.rs`.

**Builds on:** `IssuerClient` and `Endpoints` (2a); `Scanner::learn` (`crates/fusor-secrets/src/lib.rs:172`); `url::form_urlencoded::Serializer` for the body.

**Change, `issuer.rs`:** one more method, `pub(super) async fn post_form(&self, url: &Url, pairs: &[(&str, &str)]) -> Result<(u16, Vec<u8>), HttpError>`. It refuses a URL that fails `owns`, sends `Content-Type: application/x-www-form-urlencoded`, caps the body (D7), and returns any 3xx as `Redirect`.

**Change, `token.rs`,** all `pub(crate)`:

- `const RESOURCE: &str = "https://api.openai.com/v1";`. The authorisation URL of 2d uses the same constant.
- `struct Grant { access_token, refresh_token: Option<SecretString>, id_token: Option<SecretString>, expires_in: u64, scope: Option<String>, earliest_refresh_at: Option<Timestamp> }` with `access_token: SecretString`. No `Debug`.
- `enum Refusal { InvalidGrant, InvalidClient, Other(String) }`, where `Other` holds a code cleaned as S3 says.
- `enum TokenError { Refused(Refusal), Transient(HttpError), Malformed }`: `Debug`, `Display`. `fn is_transient(&self)` is true for `Transient` and `Malformed`, and for `Refused(Other(_))`.
- `#[must_use] struct Leftover`: a refresh token that no grant holds and its client ID, or nothing. Both fields are private. It has no `derive` attribute and no trait implementation: no `Debug`, no `Display`, no `Clone`. Only `request` builds one. It has one method, `async fn revoke(self, client: &IssuerClient)`, which takes the holder by value. With a token inside it calls `revoke` (below) and ignores the outcome (D12). With nothing inside it sends nothing. It returns nothing. No method reads the token out, so sending it to revocation is the only thing a caller can do with it.
- A private `request(client, scanner, client_id, pairs) -> Result<Grant, (TokenError, Leftover)>`: POST to the discovered token endpoint. `client_id` is the one in `pairs`; it is passed by name too, for step 2. `request` itself sends nothing to revocation. Every failure but the one in step 2 carries an empty `Leftover`. For a 200 whose body is a JSON object, in this order:
  1. **Learn.** Each of `access_token`, `refresh_token` and `id_token` that is present as a string is handed to `scanner.learn`, under the names `chatgpt access token`, `chatgpt refresh token` and `chatgpt id token` (S1). This comes first, before any check that can return.
  2. **Check the shape.** A string `access_token` and a number `expires_in` make a grant. Anything else is `Malformed`. **A leftover refresh token is handed back beside `Malformed`:** if the answer held a string `refresh_token`, the `Leftover` holds it and `client_id` (D12). With no `refresh_token` in the answer the `Leftover` is empty.
  3. **Read `earliest_refresh_at`,** by D9: a number or an RFC 3339 text gives `Some`; an absent field, any other form, or a time out of range gives `None`. It never makes the answer `Malformed`. `token_type` is not read.

  So a 200 that has an `access_token` and no `expires_in` is `Malformed`, and its token is already learned. If it also has a `refresh_token`, that token is in the `Leftover`, on its way to revocation.

  **Why `request` hands the token back, and does not revoke it.** The issuer may honour that refresh token, and after `Malformed` nothing else holds it. So it must be revoked. An earlier draft had `request` revoke it where it is read. That is wrong for a refresh, which calls `request` while it holds the record lock (Task 2e.2, step 6). A revocation makes up to four attempts of 30 seconds each (D6), with waits of 250 ms, 500 ms and one second between them: about two minutes. Every other process waits 45 seconds for the lock (`store.rs:24`). So a slow revocation there would make another refresh fail, and would make a sign-out fail before it removed the saved tokens. The token therefore leaves `request`, and the caller revokes it when no lock is held.

  What keeps that safe:
  - **`TokenError` stays closed (S3).** The token is not in the error. It is beside it, in a `Leftover`, which has no `Debug` and no `Display`. So the failure pair cannot be printed with `{:?}`, cannot be passed to `unwrap_err`, and cannot go through `?` into another error without being taken apart first.
  - **A caller cannot keep, copy or read the token.** `Leftover` has no `Clone` and no accessor. Its one method consumes it.
  - **A caller that forgets is caught.** Only two functions ever receive a `Leftover`. `exchange` consumes it itself, so `sign_in` never sees one. `refresh_within` (2e) is the other. `#[must_use]` makes the compiler warn when a `Leftover` is left unused in a statement, and the lint run fails on a warning. The compiler does not catch one discarded with a `_` pattern. Two tests do: `a_refresh_token_in_a_malformed_answer_is_revoked` for the exchange, and `a_slow_revocation_after_a_malformed_refresh_does_not_hold_the_lock` (Task 2e.2) for a refresh.

  A simpler shape was looked at: revoke in a background task and return at once. It was not taken. The process can exit before the task ends, and no test could then say when the request is sent.

  A 4xx with a JSON object holding a string `error` is `Refused`. Anything else is `Transient` or `Malformed`; that includes a refusal code under a status that is not 4xx, because the pages document no status for these codes (to verify on the first live run). `error_description` is never read.
- `async fn exchange(client, scanner, code: &SecretString, verifier: &SecretString, redirect_uri: &str, client_id: &str) -> Result<Grant, TokenError>`: the code-exchange row of "Protocol facts". On a failure from `request` it calls `Leftover::revoke` at once, and then returns the `TokenError` alone. That is safe because no caller holds the record lock across `exchange` (Task 2d.2, step 8; "2d: how the reviewer checks it", item 3). It sends exactly six pairs: `grant_type=authorization_code`, `client_id`, `code`, `code_verifier`, `redirect_uri` and `resource` (from OpenAI's pages, read 2026-12-15, the programme's pages). `redirect_uri` is the string the listener gave, unchanged. It sends no `client_secret` and no `scope`.
- `enum Revoked { Yes, No }` and `async fn revoke(client, refresh_token: &SecretString, client_id: &str) -> Revoked`: the revocation row. It sends exactly three pairs: `token`, `token_type_hint=refresh_token` and `client_id`. A 200 is `Yes`, whatever its body: an empty 200 is success, also for a token that was already invalid (from OpenAI's pages, read 2026-12-15, the programme's pages). So `Yes` means the token is no longer usable, not that this request ended it. A 5xx or a network error is retried three times, with waits of 250 ms, 500 ms and one second, as the same pages ask. Anything else, or a fourth failure, is `No`. A private `revoke_with(.., first_wait: Duration)` lets tests wait one millisecond. **`revoke` is never called while the record lock is held** (D12): with a 30-second timeout on each of four attempts, it can take about two minutes.

**Change, `fake.rs`:** `token_answers(Vec<ResponseTemplate>)` mounts the token endpoint to give the answers in order; `grant(claims, scope) -> ResponseTemplate` builds a success whose ID token is signed for those claims, with the tokens `fake-access-1`, `fake-refresh-1` (the number rises per call), `token_type` `Bearer` (the standard value; nothing reads it), `expires_in` 3600 and no `earliest_refresh_at`; `grant_with(claims, scope, extra: Value)` adds or replaces fields, for the tests that send `earliest_refresh_at`; `revocation_answers(Vec<u16>)`; `token_bodies()` and `revocation_bodies()` return the form pairs the fake received.

**Tests,** in `token.rs`:

- `an_exchange_sends_the_form_and_learns_every_token_before_returning`: the fake received exactly the six pairs, `resource` among them with the value `https://api.openai.com/v1`, and no `client_secret` and no `scope`. The `redirect_uri` received is the text passed in, byte for byte. The scanner given to `exchange` now redacts the access token, the refresh token and the ID token.
- `a_refusal_keeps_only_a_clean_code`: `invalid_grant`, `invalid_client`, `subscription_sharing_x` come back as themselves; a code with a space or 100 characters comes back as `unknown`; an `error_description` planted with `fake-access-1` never appears in the error's text.
- `a_token_answer_that_is_not_a_grant_is_transient_and_prints_nothing`: a 500; a 200 that is not JSON but holds `fake-access-1`; a 200 with no `access_token`; a 302. For each, `is_transient()` is true and neither `Display` nor `Debug` holds any planted token.
- `tokens_in_a_malformed_answer_are_learned_all_the_same`: a 200 with `access_token`, `refresh_token` and `id_token` and no `expires_in` is `Malformed`, and the scanner now redacts all three. A 200 with only a `refresh_token` is `Malformed`, and the scanner redacts it.
- `a_refresh_token_in_a_malformed_answer_is_revoked`: the same two answers, through `exchange`. In each, the fake's revocation endpoint received exactly one request, and its form holds that answer's refresh token, `token_type_hint=refresh_token` and the client ID given to `exchange`. The result is `Malformed`, and neither its `Display` nor its `Debug` holds the token. With revocation answering 400 the result is still `Malformed`, after one revocation request. A 200 with an `access_token`, no `expires_in` and no `refresh_token` is `Malformed` and the revocation endpoint received nothing. A good grant is returned and the revocation endpoint received nothing. So is a 400 with `error: "invalid_grant"`, and a 500: an empty `Leftover` sends nothing.
- `the_leftover_holder_cannot_be_printed_or_copied`: reads the code part of `token.rs`, as the guard tests of Task 2b.3 read a file. The line before `pub(crate) struct Leftover` is the `#[must_use]` attribute, with or without a message, and the line before that is not an attribute. The code part does not contain `for Leftover`. So the holder has no `Debug`, `Display` or `Clone`, derived or written by hand. Every `Leftover {` in the code part, leaving out those that directly follow `struct` or `impl`, is on a line after the line that starts `request` and before the next line that contains `fn `: only `request` builds one. Comments are searched too, so the file's comments avoid the words `for Leftover`.
- `the_earliest_refresh_time_is_read_in_either_form_or_left_out`: a grant with `earliest_refresh_at` as a number of seconds gives that time. As RFC 3339 text it gives the same time. With no such field, with `true`, with text that is no time, and with a number too large for a time, the grant is still returned and the field is `None`.
- `revocation_retries_a_5xx_three_times_then_gives_up`: the form received holds exactly `token`, `token_type_hint=refresh_token` and `client_id`. Answers 503, 503, 200 give `Yes` after three requests; four 503s give `No` after four; a 400 gives `No` after one. A 200 with an empty body gives `Yes` after one, and so does a 200 with a body. A fake that is shut down gives `No` after four attempts.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::token`.

**Token safety.** This is where tokens first exist. The code and the verifier travel only in the POST body, never in a URL. The response body is parsed and dropped; no error keeps it, so a malformed body that holds a token cannot be printed. Learning happens inside `request`, before the shape check, so no caller can skip it and no early return can come first. A refresh token in an answer that is not a grant leaves `request` only inside a `Leftover`, which cannot be printed, copied or read, and which `exchange` sends to revocation at once. So that token is never in an error, and is not left live with nothing to revoke it. `Grant` has no `Debug`. `reqwest`'s own error, which can print a URL, is reduced to `HttpError` at once.

### Task 2c.3: ending a sign-in only if it still holds the refused token

This was Task 2e.1. It moved here to keep 2e under the size limit. It touches only `store.rs`, needs nothing from 2d, and has no caller until Task 2e.2.

**File:** `store.rs`.

**Change.** `Locked::end_if_holds(&self, refused_refresh_token: &str, drop_client: bool) -> Result<bool, StoreError>`: load under the lock. If the record is `signed_in` and its refresh token equals the refused one, set `state` to `ended` and `tokens` to null; when `drop_client`, also remove the account's entry from `clients`; write; return true. Otherwise write nothing and return false. `account`, `pending_client`, `plan_usage` and `notice_shown` are kept.

**Test:** `a_sign_in_is_ended_only_while_it_still_holds_the_refused_token`: over a `signed_in` record, the refused token ends it and the file holds neither token. Another token returns false and the bytes are unchanged. So do a `signed_out` record, a `none` record and no record. With `drop_client` the account's client ID is gone and another account's stays.

**Run:** `cargo test --locked -p fusor-code --bin fusor chatgpt::store`.

**Token safety.** The refused token is compared, never formatted. The function's error is `StoreError`, which holds no content (`store.rs:79-86`).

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

**Sandbox limits: left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full; any `chatgpt::` test the sandbox could not run for want of a loopback socket, listed by name.

## 2c: out of scope

- Everything in "Out of scope for all of step 2" at the end of this plan.
- Everything of 2d and 2e: `flow.rs`, `refresh.rs`, `refresh_grant`, `REFRESH_REFUSALS`, any caller of `end_if_holds`, sign-out.
- Any change to the manifests or the lock file.

## 2c: how the reviewer checks it

1. In `token.rs`, `learn` is called on each of the three tokens inside `request`, before the shape check, before the function returns and before any `?` that follows the parse. Move the three calls below the shape check for a moment: `tokens_in_a_malformed_answer_are_learned_all_the_same` fails. Move them below the return: `an_exchange_sends_the_form_and_learns_every_token_before_returning` fails too. Restore them.
2. `Grant` has no `Debug`. No variant of `TokenError` holds a body, a URL, a query, a token or a `reqwest::Error`. `error_description` is never read.
3. `Leftover` has private fields, `#[must_use]`, no `derive`, no trait implementation and no method but `revoke(self, ..)`. Only `request` builds one. Add `#[derive(Debug)]` to it for a moment: `the_leftover_holder_cannot_be_printed_or_copied` fails. Restore it.
4. `request` calls `revoke` nowhere. Every `Malformed` return in `request` that follows the parse of a 200 carries the answer's refresh token in the `Leftover`, when there is one. `exchange` calls `Leftover::revoke` on every failure before it returns. Remove that call from `exchange` for a moment, with `let _ =` in its place: `a_refresh_token_in_a_malformed_answer_is_revoked` fails. Restore it.
5. `post_form` refuses a URL that fails `owns` before it sends anything, and follows no redirect.
6. `set_pending_client` changes only `pending_client`, and writes nothing over an unreadable record. `end_if_holds` writes only when the record is `signed_in` and holds the refused token, and nothing calls it yet.
7. `revoke` sends the token only in a POST body and retries only a 5xx or a network error. `exchange` sends `resource` and no `client_secret`. A grant is never refused for its `earliest_refresh_at`.
8. The two guard tests of 2b still pass and now also cover `token.rs`.
9. No manifest, lock or policy change. Nothing outside tests calls the module. `fusor --help` is unchanged.
10. Nothing under "2c: out of scope" appears in the diff.

---

# Part 2d: sign-in and switch

**Base:** `main` after 2c merges. **Estimate:** about 1,200 changed lines. **Needs from the integrator:** nothing. Cells 1 and 2 of the table in "Needs the integrator first" (`SCOPES` and `HOST_ID_PARAM`) are filled.

## 2d files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/flow.rs` | New. The authorisation URL, `sign_in`, the switch. |
| `crates/fusor-code/src/chatgpt/fake.rs` | A helper that plays the browser; a revocation answer, a token answer and a key-set answer that each run a closure first; a clock the tests set. |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `flow`. |

No manifest or lock change. `store.rs`, `token.rs` and `issuer.rs` do not change.

## 2d tasks

### Task 2d.1: the authorisation URL

**File:** `flow.rs`.

**Builds on:** `Endpoints::authorization` (2a); `random::public32`, `random::verifier`, `random::challenge`; `host::load_or_create`; `Listener::redirect_uri` (2b).

**Change,** all `pub(crate)` unless said:

- Constants: `NEW_CLIENT = "dynamic_agent_client"`, `AGENT_NAME = "Fusor"`, `PLAN_SCOPE = "chatgpt.tokens.use.direct"`, and `SCOPES` and `HOST_ID_PARAM` from cells 1 and 2 of the integrator's table. `SCOPES` is an array of six, in the cell's order. `RESOURCE` is `token::RESOURCE` (2c). Each carries a one-line comment that names its source: "OpenAI's sign-in page, read 2026-12-15; confirm on the first live run".
- `enum ClientChoice { New, Pending(String), Account { sub: String, client_id: String } }`.
- A private `struct Attempt { state: String, nonce: String, verifier: SecretString }`. No `Debug`.
- A private `fn authorise_url(endpoints, choice, host_id, redirect_uri, attempt, reconsent: bool) -> String`: the authorisation endpoint with the parameters below, added with `Url::query_pairs_mut`, which encodes each value. The list is the sign-in page's (from OpenAI's pages, read 2026-12-15), less the two optional hints.
  - Always, ten names: `response_type=code`, `client_id`, `ext_agent_host_id` (through `HOST_ID_PARAM`), `redirect_uri`, `scope` (the six of `SCOPES` joined by single spaces, always all six), `resource`, `state`, `nonce`, `code_challenge_method=S256`, `code_challenge`.
  - `client_id` is `NEW_CLIENT` for `New`, and the issued client ID for `Pending` and `Account`.
  - `agent_name_hint=Fusor` only for `New`. It is left out of every re-authorisation, as the page asks.
  - `prompt=consent` only when `reconsent`. This is how plan usage is turned back on: the full scope set and `prompt=consent`.
  - Never `id_token_hint`, `login_hint` or `force_reconsent`.
  - `redirect_uri` is the listener's string, unchanged. The function does not build or edit it.
- `fn has_plan_scope(scope: &str) -> bool`: true when a whole space-separated word equals `PLAN_SCOPE`.

**Test:**

- `the_authorisation_url_carries_no_token_and_never_reaches_a_log` (spec), first half. For each of the three choices the URL starts with the fake's authorisation endpoint and holds exactly the expected parameter names, each once: the ten for `Pending` and `Account`, and those with `agent_name_hint` for `New`. `client_id` is `dynamic_agent_client` only for `New`. `scope` decodes to exactly `openid profile email offline_access resource.invoke chatgpt.tokens.use.direct`, written out in the test and not built from `SCOPES`. `HOST_ID_PARAM` is `ext_agent_host_id` and its value is the host identifier given. `resource` is `https://api.openai.com/v1`. `redirect_uri` decodes to the string given, starts with `http://127.0.0.1:` and ends with `/auth/callback`. `code_challenge` is the challenge of the attempt's verifier. The URL holds no `id_token_hint`, no `login_hint`, no `force_reconsent`, no `code_verifier`, and not the verifier's text. `prompt` is present only with `reconsent`, with the value `consent`, and the scope is the same six with it. The second half is added to the same test in Task 2d.2.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow`.

**Token safety.** The URL is the one value in this step that is shown to a person and, in step 5, passed to an opener as an argument. So it must hold no secret: the test checks the full list of parameter names, which catches an added hint. The record is not an input to `authorise_url`, so a stored token cannot reach it by construction. The URL is visible to other local processes once an opener has it; the checks of Task 2d.2, step 10, are written with that in mind.

### Task 2d.2: sign-in and re-authorisation

**Files:** `flow.rs`, `fake.rs`.

**Builds on:** everything above; `store::load` (`store.rs:131-159`); `store::lock` (`store.rs:327-329`); `Locked::load` and `write`; `Timestamp::now` and `checked_add` (`crates/fusor-protocol/src/timestamp.rs:37`, `51`).

**Change,** all `pub(crate)`:

- `struct Ctx<'a> { fusor_dir: &'a Path, client: &'a IssuerClient, scanner: &'a Scanner }`.
- `struct Options { switch: bool, reconsent: bool, port: Option<u16> }`.
- `struct SignedIn { email: Option<String>, plan_usage: bool, old_tokens_revoked: Option<bool> }`. The last is `Some` only after a switch that replaced tokens.
- `enum SignInError { Store(StoreError), HostId(HostIdError), Random, Listen(ListenError), Discovery(DiscoveryError), Denied { error: String }, NoClientId, OtherClient, OtherAccount, IdToken(IdTokenError), NoIdToken, Exchange(TokenError), ClientDropped }`: `Debug` and `Display`. The texts follow spec section 8: `OtherAccount` names `--switch`; `Exchange(Refused(InvalidGrant))` says "Sign in again"; `ClientDropped` says "Run `fusor login`"; `Listen(PortBusy)` names the port.
- `fn port_for(options: &Options, choice: &ClientChoice) -> Port`: `Given` for a given port; else `Default { may_fall_back }`, false for `New` and true for `Pending` and `Account` (D18).
- `async fn sign_in(ctx: &Ctx<'_>, options: &Options, present: impl FnOnce(&str)) -> Result<SignedIn, SignInError>`, and a private `sign_in_within(.., limits: &Limits, now: impl Fn() -> Timestamp)` that it calls with `Limits::SPEC` and the function `Timestamp::now`. The last argument is a clock, not a time: see "The clock" below.

Every store call that takes the lock runs on a blocking task (D21).

**The clock.** The browser wait of step 5 can last five minutes, and the requests and the lock wait after it can add more than a minute. So `sign_in_within` holds no time across a wait. It reads the clock three times, each at the point of use:

- **the grant time,** in step 8, as soon as `exchange` returns a grant. It sets `expires_at` and `refresh_issued_at`: an access token's life counts from its issue.
- **the check time,** in step 9, after the key set is fetched and just before `verify`. It is the `now` that `verify` takes.
- **the storing time,** in step 11, under the lock, just before the record is built. It sets the fall-back `earliest_refresh_at` (D9).

The clock is not read before step 8. `idtoken::verify` keeps its `now: Timestamp`: it waits on nothing, so a time is right there.

**The steps of `sign_in_within`,** in order:

1. Load the record with the plain `store::load`. An unreadable record is `Store(..)` and nothing else happens (spec 8).
2. Choose the client. Without `switch`: the record's account and its entry in `clients` give `Account`; otherwise a `pending_client` gives `Pending`; otherwise `New`. With `switch`: `Pending` when one is set, else `New`.
3. Load or create the host identifier. Discover the endpoints. Bind the listener on `port_for(options, choice)`.
4. Make the attempt: `state`, `nonce`, the verifier (learned as it is made). Build the URL. Call `present` with it, once.
5. Wait for the callback. No lock is held during the wait. `Denied` ends the attempt with the cleaned word.
6. Learn the code under the name `chatgpt sign-in code` (S1). Then check the returned `client_id`: `New` must have one, else `NoClientId`. A returned ID equal to `NEW_CLIENT` counts as none, so it is `NoClientId` too: `dynamic_agent_client` is never saved (the sign-in page); `Pending` by D15, else `OtherClient`; `Account` must have none or the same, else `OtherClient`. No token request has been made yet. Call the ID that will be sent to the token endpoint "the client ID used".
7. For `New`: take the lock, call `set_pending_client` with the returned ID, release the lock. This happens before the exchange.
8. Exchange the code, with the client ID used and the listener's `redirect_uri`, the same string that went into the URL. On `Refused(InvalidClient)`: take the lock, load, and drop the client ID used **only where the record still holds that same ID**: set `pending_client` to null if it equals the ID used, and remove an entry of `clients` whose value equals the ID used. A different ID in either place was put there by another process during the wait and stays. Write only if something changed, release the lock, and return `ClientDropped`. A store failure here is returned as `Store(..)`. Any other exchange failure returns `Exchange(..)`; the pending client stays. For `Exchange(Malformed)`, a refresh token in the answer was already sent to revocation inside `exchange` (Task 2c.2). No lock is held at that point: the lock of step 7 was released before the exchange. On a grant, read the clock: this is the grant time.

   **From here on a grant exists.** Every return below that does not store it first revokes its refresh token, best effort, with the client ID used (D12). The steps say "revoke the grant" for that.
9. A grant with no refresh token is `Exchange(Malformed)`; there is nothing to revoke. A grant with no ID token: revoke the grant, return `NoIdToken`. Fetch the key set, then read the clock for the check time, and verify the ID token against the issuer, the client ID used and the attempt's `nonce`. Drop the ID token (S8). On a failure to fetch or to verify: revoke the grant, return `IdToken(..)`.
10. Take the lock and load again. If the lock cannot be taken: revoke the grant, return `Store(..)`. If the record cannot be read: release the lock first, then revoke the grant, and return `Store(..)`. No revocation request is sent while the lock is held (D12). Then, without `switch`, refuse the sign-in when either of these holds:
    - the record just loaded names an account whose `sub` is not the verified one. This holds whatever its state, and whether or not that account still has an entry in `clients`;
    - the choice in step 2 was `Account { sub, .. }` and that `sub` is not the verified one. This covers a record that was forgotten or replaced during the wait.

    To refuse: release the lock, revoke the grant, and return `OtherAccount`. Nothing is written.

    Then, still under the lock and before step 11, **capture what a switch will revoke**: the tokens in the record just loaded, that record's account, and that account's entry in `clients`. These are "the old tokens" and "the old client ID" of step 12. The copy of the record from step 1 is not used again after step 2.
11. Read the clock: this is the storing time. Build the new record from the one just loaded: `state` `signed_in`; the account from the claims; `clients[sub]` set to the client ID used, the other entries kept; `pending_client` set to null only when it equals the client ID used, and kept otherwise; `plan_usage` from `has_plan_scope`; `notice_shown` false (D10); the tokens, with `expires_at` the grant time plus `expires_in`, `refresh_issued_at` the grant time, `earliest_refresh_at` the grant's when it has one and the storing time plus 60 seconds otherwise (D9), and `scope` as granted (empty when absent). Write it. If the write fails: release the lock, revoke the grant, return `Store(..)`. Release the lock.
12. With `switch`, when step 10 captured old tokens: learn them (S1), then revoke the old refresh token with the old client ID, and report the outcome in `old_tokens_revoked`. With no old client ID there is nothing to send: report `Some(false)`. Without `switch`, replaced tokens are not revoked (D11).

**Why step 10 refuses so widely.** The authorisation URL is visible to other local processes once an opener holds it. Such a process can replay the URL in its own browser, with its own account, and deliver that code to the listener. The verified `sub` is then not the person's. For an account that already exists, the `sub` check is the only thing that stops the other account's tokens being stored. So it must not depend on a `clients` entry, which step 8 can remove.

**Why step 12 uses the record of step 10.** The wait in step 5 can last five minutes with no lock held. A running session can rotate the old account's refresh token in that time. The copy from step 1 would then hold a dead token: the switch would revoke that, leave the live one, and could still say it revoked the old tokens. And on a switch back to the same account, step 11 overwrites `clients[sub]`, so the old client ID must be taken before it.

**Change, `fake.rs`:** `async fn browse(url: &str, answer: Browser)`, which reads `redirect_uri` and `state` from the URL and sends one GET to the callback, as the browser would. The code it sends is `fake-code-1` or longer (S7). `enum Browser { Approve { client_id: Option<&str> }, Deny(&str), WrongState }`. The tests' `present` sends the URL through a channel to a task that calls `browse`; that task can run a closure first, so a test can change the record "during the wait". Also `revocation_answer_after(closure, status)`, which runs the closure when a revocation request arrives and then answers; Task 2d.3 and 2e use it. `token_answer_after(closure, ResponseTemplate)` and `key_set_answer_after(closure)` do the same for the token endpoint and the key set. And `struct TestClock`: a time behind a shared mutex, with `at(text)`, `advance(seconds)` and `reader() -> impl Fn() -> Timestamp`. It moves only when a test moves it, so no test sleeps and every stored time can be compared exactly.

**Tests,** in `flow.rs`. Each uses a temporary directory, a `FakeIssuer`, a scanner made with `Scanner::empty()`, `Options { port: Some(0), .. }`, and a `TestClock` whose reader is passed to `sign_in_within`. Below, "the clock's time" is the time that clock shows; it stands still unless the test says it moves:

- `a_first_sign_in_stores_the_tokens_and_learns_them_first`: the result has the fake's email and `plan_usage` true. The record is `signed_in` with the account, `clients[sub]` the returned ID, no pending client, `notice_shown` false, both tokens, and the three times as D9 and step 11 say: with no `earliest_refresh_at` in the grant, the stored one is the clock's time plus 60 seconds. A second run, where the grant carries `earliest_refresh_at` ten minutes after the clock's time: the stored one is that time. The exchange form the fake received holds the same `redirect_uri` as the URL given to `present`. The file has mode 0600 and holds no ID token. The scanner redacts the access token, the refresh token, the ID token, the code and the verifier. `host-id` now exists.
- `the_token_times_are_read_after_the_waits_not_before_them`: the clock starts at a time T. The closure "during the wait" moves it on three minutes, as a person who takes that long to approve would. The closure of `token_answer_after` moves it on 10 seconds. The closure of `key_set_answer_after` moves it on 20 seconds. The grant has `expires_in` 3600 and no `earliest_refresh_at`. The record then holds `refresh_issued_at` T plus 3 minutes 10 seconds, `expires_at` one hour after that, and `earliest_refresh_at` T plus 4 minutes 30 seconds: the storing time, T plus 3 minutes 30 seconds, plus 60. None of the three is counted from T. A second run with the same three moves, where the ID token's `exp` is T plus 2 minutes: the result is `IdToken(Expired)`, because the check time is T plus 3 minutes 30 seconds and the leeway is 60 seconds; the record is unchanged and the grant was revoked. With a time taken before the wait that token would pass.
- `the_authorisation_url_carries_no_token_and_never_reaches_a_log` (spec), second half: `present` is called exactly once. A sign-in over a `signed_in` record yields a URL that holds neither stored token. For a denied sign-in and a timed-out one, the error's `Display` and `Debug` hold neither the URL, the `state`, the `nonce` nor the challenge. The guard test of Task 2b.3 covers the absence of any print or log call.
- `a_new_client_id_is_kept_when_the_exchange_fails` (spec): a first sign-in whose callback returns `fake-new-client` and whose exchange answers `invalid_grant`. The error is `Exchange(Refused(InvalidGrant))` and its text says "Sign in again". The record is `none` with `pending_client` `fake-new-client` and no tokens. The next attempt's URL has that `client_id` and no `agent_name_hint`. The same holds after a 500. After `invalid_client` the error is `ClientDropped` and the pending client is gone. A callback that returns `dynamic_agent_client` as the client ID is `NoClientId`: there is no record afterwards, and the token endpoint got no request.
- `an_invalid_client_drops_only_the_id_that_was_sent`: a re-authorisation over a `signed_in` record answers `invalid_client`: the account's entry in `clients` is gone, and `state`, the tokens and `pending_client` are as before. A second run, where the closure "during the wait" writes another client ID for the account: the error is still `ClientDropped` and the other ID stays.
- `a_failed_switch_or_first_sign_in_changes_nothing` (spec). The failures: denied; timed out (a 100 ms wait); an ID token with the wrong `nonce`; an exchange answering 500. For a first sign-in from no record: afterwards there is no record, or a `none` record that holds only a pending client. For a switch from a `signed_in` record: the record is equal to the one before but for `pending_client`, and the fake's revocation endpoint received no request for the old refresh token.
- `a_reauthorisation_with_another_client_id_or_account_is_rejected` (spec): over a `signed_in` record, a callback that returns another `client_id` is `OtherClient` and the token endpoint got no request. An ID token for another `sub` is `OtherAccount`; its text names `--switch`; the record's bytes are unchanged; the refused grant's refresh token was sent to revocation; the scanner redacts the refused tokens. The same holds in each of these cases:
  - over a `signed_out` record that still names the account;
  - **the dropped-client case:** over a `signed_in` record whose account has no entry in `clients` and with no pending client, as step 8 leaves it. The sign-in runs as a new registration, another `sub` returns, and the result is `OtherAccount`. The record keeps its account and its tokens; only `pending_client` may differ;
  - **the forgotten-record case:** over a `signed_in` record, the closure "during the wait" removes the record file. Another `sub` returns. The result is `OtherAccount`, no record holds the other account's tokens, and the grant was revoked.
- `an_id_token_that_fails_its_check_stores_nothing`: a bad signature gives `IdToken(Signature)`; a grant with no ID token gives `NoIdToken`; the record is unchanged in both, and in both the grant's refresh token reached the revocation endpoint.
- `a_grant_that_cannot_be_stored_is_revoked`: the closure "during the wait" replaces the record file with text that will not load. The result is `Store(..)`, the file's bytes are that text, and the grant's refresh token reached the revocation endpoint.
- `a_pending_client_from_a_failed_switch_survives_a_reauthorisation`: a `signed_in` record for `first` that also holds a `pending_client`. A sign-in without `switch` uses `first`'s client. Afterwards `pending_client` is unchanged.
- `a_sign_in_without_the_plan_scope_is_kept_but_disabled` (spec): the grant's scope lacks the plan scope. The result is `Ok` with `plan_usage` false; the record is `signed_in` with `plan_usage` false and its tokens. A scope `chatgpt.tokens.use.directory` does not count. A grant with no `scope` gives `plan_usage` false.
- `an_unreadable_record_stops_sign_in_before_anything_is_shown`: for each unreadable file, the error is `Store(..)`, `present` was never called, and the fake received no request.
- `a_new_registration_does_not_fall_back_from_a_busy_port`: tested on `port_for`, not on port 1455. It returns `Default { may_fall_back: false }` for `ClientChoice::New`, `Default { may_fall_back: true }` for `Pending` and for `Account`, and `Given` for a given port whatever the choice. And step 2's choice is `New` for no record, for a `none` record with no pending client, and for a `switch` over a record that holds other accounts' client IDs and no pending client.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow chatgpt::store`.

**Token safety.** The order is the protection. The verifier is learned at creation. The code is learned before the first check that can fail. The tokens are learned inside `exchange`, before `sign_in` sees them. So every early return in steps 6 to 11 happens with the scanner already knowing every secret made so far. No error variant holds a secret, and the tests read both `Display` and `Debug` of each. Every grant that is not stored is revoked, so a refused or failed sign-in leaves no live token outside the record. The ID token is dropped in step 9. `Attempt`, `Grant` and `Record` have no `Debug`, so they cannot be printed by a failed assertion. The lock is not held across the browser wait, and nothing read before the wait is trusted after it but the client choice.

### Task 2d.3: the switch

**File:** `flow.rs`. The code is step 2's `switch` branch and steps 10 and 12 of Task 2d.2; this task adds its tests.

**Tests:**

- `a_switch_stores_the_new_account_then_revokes_the_old_tokens`: over a `signed_in` record for `first`, a switch where `second` signs in. The URL has `client_id=dynamic_agent_client`. The record is `signed_in` for `second`; `clients` holds both accounts' IDs. The revocation endpoint received the old refresh token with `first`'s client ID, after the record was written: the closure of `revocation_answer_after` reads the record file and finds `second` already stored. `old_tokens_revoked` is `Some(true)`; with the endpoint answering 503 four times it is `Some(false)` and the new sign-in still stands.
- `a_switch_revokes_the_token_the_record_holds_after_the_wait`: over a `signed_in` record for `first`, the closure "during the wait" writes the same record with a new refresh token, as a running session's refresh would. `second` signs in. The revocation endpoint received the new refresh token and never the one the record held when the sign-in started. `old_tokens_revoked` is `Some(true)`.
- `a_switch_back_to_a_known_account_replaces_its_client_id`: a switch where `first` itself returns stores the new client ID over the old one. The revocation request carried the old client ID, not the new one.
- `a_switch_from_a_signed_out_record_revokes_nothing`: `old_tokens_revoked` is `None`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow`.

**Token safety.** The old tokens are the ones loaded under the lock in step 10, and they are learned before the revocation request (S1). The old refresh token travels only in a POST body to the issuer's revocation endpoint.

## 2d verification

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

**Sandbox limits: left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full; any `chatgpt::` test the sandbox could not run for want of a loopback socket, listed by name. Every `sign_in` test needs one.

## 2d: out of scope

- Everything in "Out of scope for all of step 2" at the end of this plan.
- Everything of 2e: `refresh.rs`, `refresh_grant`, `REFRESH_REFUSALS`, any caller of `end_if_holds`, `sign_out`.
- Any change to `store.rs`, `token.rs`, `issuer.rs`, the manifests or the lock file.

## 2d: how the reviewer checks it

1. `SCOPES` and `HOST_ID_PARAM` match cells 1 and 2 of the integrator's table, letter for letter and in order, and every protocol constant carries the comment that names its source. `authorise_url` sends `agent_name_hint` only for `New`, never a hint, and never builds a redirect URI of its own. The text `dynamic_agent_client` is never written to the record.
2. `Attempt`, `Grant`, `Callback` and `Claims` have no `Debug`. No variant of `SignInError` holds a body, a URL, a query or a `reqwest::Error`.
3. In `sign_in_within`: the code is learned before the client-ID check; `set_pending_client` runs before `exchange`; the record is loaded again under the lock before the write; no lock is held across `wait`, `exchange`, `fetch_keys` or `revoke`. That includes the return in step 10 for a record that cannot be read: the lock is released before the grant is revoked.
4. `sign_in_within` takes a clock and holds no `Timestamp` across an `await` or a lock wait. It reads the clock after `exchange` returns, after `fetch_keys` returns, and under the lock before the write, and nowhere before the browser wait. Read the clock once at the top for a moment and use that value throughout: `the_token_times_are_read_after_the_waits_not_before_them` fails. Restore it.
5. `authorise_url` does not take the record or a token as an input.
6. The other-account refusal in step 10 does not read `clients`. Make it depend on a `clients` entry for a moment: the dropped-client case of `a_reauthorisation_with_another_client_id_or_account_is_rejected` fails. Restore it.
7. Step 12 reads the tokens and the client ID captured in step 10, never the record of step 1. Point it at the step 1 record for a moment: `a_switch_revokes_the_token_the_record_holds_after_the_wait` fails. Restore it.
8. Every return after a successful exchange either stores the grant or revokes it. Read each `return` and each `?` after the `exchange` call.
9. On `invalid_client`, a client ID is removed only where it equals the one sent. Step 11 clears `pending_client` only when it equals the client ID used.
10. `port_for` gives no fall-back for `ClientChoice::New`, whatever the record holds (D18).
11. A re-authorisation revokes nothing it replaces; a switch revokes only after the write (D11).
12. The five spec tests of this part exist under their names in `flow.rs`.
13. The two guard tests of 2b still pass and now also cover `flow.rs`.
14. No manifest, lock or policy change. Nothing outside tests calls the module. `fusor --help` is unchanged.
15. Nothing under "2d: out of scope" appears in the diff.

---

# Part 2e: refresh and sign-out

**Base:** `main` after 2d merges. **Estimate:** about 1,285 changed lines, close to the limit of 1,300. **Needs from the integrator:** nothing. Cell 3 of the table in "Needs the integrator first" (`REFRESH_REFUSALS`) is filled.

## 2e files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/store.rs` | No change. `Locked::end_if_holds` is there from 2c (Task 2c.3). `Locked::sign_out` does not change (Task 2e.3 says why). |
| `crates/fusor-code/src/chatgpt/token.rs` | Add `REFRESH_REFUSALS`, `refresh_grant` and `ends_sign_in`. |
| `crates/fusor-code/src/chatgpt/refresh.rs` | New. `refresh`. |
| `crates/fusor-code/src/chatgpt/flow.rs` | Add `sign_out`. |
| `crates/fusor-code/src/chatgpt/issuer.rs` | In its tests module only: `IssuerClient::with_timeout(issuer, Duration)`, a client with a short timeout for one test. No change outside tests. |
| `crates/fusor-code/src/chatgpt/fake.rs` | A delayed token answer. A revocation answer that is held back for one token. |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `refresh`. |

No manifest or lock change.

## 2e tasks

There is no Task 2e.1. `Locked::end_if_holds` is Task 2c.3 and is already merged when this part starts.

### Task 2e.2: refresh

**Files:** `token.rs`, `refresh.rs`, `issuer.rs` (tests module only), `fake.rs`.

**Builds on:** `token::request` and `token::Leftover` (Task 2c.2); `Locked::end_if_holds` (Task 2c.3); `Ctx` and `has_plan_scope` (2d); `store::load`, `store::lock_within` and `store::LOCK_WAIT` (`store.rs:331`, `24`); `StoreError::is_transient` (`store.rs:89-91`); `Timestamp` ordering and arithmetic (`timestamp.rs:51`, `120-133`).

**Change, `token.rs`:** `const REFRESH_REFUSALS`, the six codes of cell 3 of the integrator's table, with a comment that names the source: "OpenAI's errors page, read 2026-12-15; confirm on the first live run". `async fn refresh_grant(client, scanner, refresh_token: &SecretString, client_id: &str) -> Result<Grant, (TokenError, Leftover)>`: the refresh row of "Protocol facts". Unlike `exchange`, it revokes nothing itself. Its caller holds the record lock, so it passes the `Leftover` of `request` on, and the caller sends it to revocation after the lock is released (step 9). It sends exactly four pairs: `grant_type=refresh_token`, `client_id`, `refresh_token` and `resource` (from OpenAI's pages, read 2026-12-15, the programme's pages). It sends no `scope` and no `client_secret`. `fn ends_sign_in(&Refusal) -> bool` is true for `InvalidClient`, for `InvalidGrant`, and for `Other(code)` when the code is one of `REFRESH_REFUSALS`. It is false for every other code.

**Change, `refresh.rs`,** all `pub(crate)`:

- `enum Why<'a> { Due, Rejected(&'a str) }`. `Rejected` holds the access token that just got a 401; step 3 uses it.
- `struct Access { token: SecretString, expires_at: Timestamp }`. No `Debug`.
- `enum Ended { NotSignedIn, OtherAccount, Refused, ClientDropped, PlanUsageWithdrawn }`.
- `enum RefreshError { Ended(Ended), Transient, Store(StoreError) }`: `Debug` and `Display`. A lock timeout becomes `Transient`. Step 3 of the build order maps `Ended` to `sign_in_ended`; this step defines no error class.
- `async fn refresh(ctx: &Ctx<'_>, launch_sub: &str, why: Why<'_>) -> Result<Access, RefreshError>`. It calls the one private function that does the work: `refresh_within(ctx, launch_sub, why, now: impl Fn() -> Timestamp, lock_wait: Duration)`, with the function `Timestamp::now` and `store::LOCK_WAIT`. `now` is a clock, not a time: discovery can take 30 seconds, the lock wait 45 and the request 30, so each step that needs the time reads it then (steps 3, 5 and 7). Tests call `refresh_within` directly, to pass a clock they set and, in one test, a short lock wait. There is no other entry.

**The steps of `refresh_within`:**

1. Plain load. Then, in this order, with no request made and nothing written in any of these:
   - an unreadable record: `Store(..)`;
   - no record, a state other than `signed_in`, or `plan_usage` false: `Ended(NotSignedIn)`;
   - another account than `launch_sub`: `Ended(OtherAccount)`;
   - **no entry in `clients` for the account: `Ended(ClientDropped)`.** A sign-in can leave this (Task 2d.2, step 8). There is no client ID to send, so there is no request.
2. Learn both stored tokens (S1).
3. Read the clock, and decide whether a refresh is wanted. For `Due`: `expires_at` is under five minutes after that time, and `earliest_refresh_at` is not after it. For `Rejected(t)`: the stored access token equals `t`. If not wanted, return the stored access token.
4. Discover the endpoints, before the lock (D19). A failure is `Transient`.
5. Take the lock with `lock_within(.., lock_wait)` on a blocking task (D21). Load again under the lock and repeat steps 1 to 3 on what is there now, with a new reading of the clock: the time of step 3 is not used again. If a refresh is no longer wanted, another process has done it: return that token and make no request.
6. Call `refresh_grant` with the stored refresh token and the account's client ID, still holding the lock. This request is the only network call made under the lock (D19). On a failure, take the pair apart into the `TokenError` and the `Leftover`. Steps 8 and 9 say what happens to each.
7. On a grant: read the clock again. The lock is still held, so this one reading is both the time the grant arrived and the time of storing. The new tokens are already learned. The new record keeps everything but the tokens and `plan_usage`. The refresh token is the new one, or the old one when the answer has none. The scope is the new one, or the old one when the answer has none. The three times are set from that reading: `expires_at` is it plus `expires_in`, `refresh_issued_at` is it, and `earliest_refresh_at` is the new grant's when it has one, and it plus 60 seconds otherwise (D9). `plan_usage` is `has_plan_scope` of that scope. Write. If the write fails: release the lock, then, when the answer carried a new refresh token, revoke it best effort with the account's client ID (D12: it will not be stored), and return `Transient`; the record still holds the old token, so the next refresh is likely refused and ends the sign-in, as in step 9. If `plan_usage` is now false, return `Ended(PlanUsageWithdrawn)`; the tokens stay stored. Otherwise return the new access token.
8. On a refusal for which `ends_sign_in` is true: call `end_if_holds` with the refresh token that was sent, and `drop_client` true for `invalid_client`. Then release the lock and call `Leftover::revoke`; it is empty here and sends nothing. Return `Ended(ClientDropped)` or `Ended(Refused)`. For the six codes this is what the errors page asks: the tokens are removed and the saved client ID is kept for the next sign-in. For `invalid_client` it is the spec's rule, kept as "Needs the integrator first" explains.
9. On anything else: write nothing. **Release the lock: drop the guard. Only then call `Leftover::revoke`.** Then return `Transient`. This covers a timeout, a network error, a redirect, a 5xx, a body that is not a grant, and any other code, `subscription_sharing_usage_unavailable` included. When a 200 that is not a grant held a new refresh token, the `Leftover` holds it, and this is where it is sent to revocation (Task 2c.2, D12). Otherwise the `Leftover` is empty and nothing is sent. The record is not written either way.

   **The lock is released first because a revocation can take about two minutes** (Task 2c.2), and every other process waits 45 seconds for the lock. Held across it, the lock would make another refresh fail and would make a sign-out fail before it removed the saved tokens. The call itself still waits for the revocation to end; only the lock does not.

   **What this does to the sign-in, on purpose.** The record still holds the old refresh token, which the issuer has probably replaced, and the new one is now revoked; so the next refresh is likely to be refused, step 8 then ends the sign-in, and the person is told that the sign-in has ended and to run `fusor login`, which uses the saved client ID.

**Change, `fake.rs`:** `token_answer_delayed(Duration, ResponseTemplate)`. `revocation_held(token, Duration)`: when a revocation request that carries that token arrives, the fake sends a signal on a channel at once, and answers 200 only after the given time. It returns the receiving end of the channel. Every other revocation request is answered 200 at once. The token and revocation answers that run a closure first, and `TestClock`, are already there from 2d.

**Change, `issuer.rs`, tests module only:** `IssuerClient::with_timeout(issuer, Duration)`, the same client with another timeout.

**Tests,** in `refresh.rs`. Records are planted through `Locked::write`. The clock is a `TestClock` (2d) whose reader is passed in, so no test sleeps to make a token due. Below, `now` is the time that clock shows; it stands still unless the test says it moves:

- `a_token_not_yet_due_is_returned_with_no_request`: six minutes left; and under five minutes left but `earliest_refresh_at` in the future. With that same record, `Why::Rejected` with the stored access token does make a request: a 401 does not wait for `earliest_refresh_at`. The fake received nothing. The stored tokens are redacted by the scanner afterwards.
- `a_refresh_rotates_the_token_and_learns_it_before_writing`: the form sent has exactly `grant_type`, `refresh_token`, `client_id` and `resource`, and no `scope` and no `client_secret`. The record holds the new pair and new times: with no `earliest_refresh_at` in the answer the stored one is `now` plus 60 seconds, and with one in the answer it is that time; `notice_shown` and `clients` are unchanged. The scanner redacts the new pair. An answer with no `refresh_token` keeps the old one.
- `the_refresh_times_are_read_when_the_grant_arrives`: the clock starts at a time T. Another guard holds the lock; the test moves the clock on 20 seconds and then drops that guard. The closure of `token_answer_after` moves the clock on 10 seconds more. The answer has `expires_in` 3600 and no `earliest_refresh_at`. The record then holds `refresh_issued_at` T plus 30 seconds, `expires_at` one hour after that, and `earliest_refresh_at` T plus 90 seconds. None is counted from T.
- `the_second_look_under_the_lock_uses_a_fresh_time`: the stored token is due at T. Another guard holds the lock. While `refresh_within` waits for it, the test writes a record with another token pair, with four minutes left and `earliest_refresh_at` T plus 15 seconds, moves the clock on 20 seconds, and drops the guard. The token endpoint received one request, carrying the refresh token of that second record: at T plus 20 seconds a refresh is allowed. With the time of step 3 reused, it would have looked too early and no request would have been made.
- `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out` (spec). (a) `invalid_grant`: `Ended(Refused)`; the record is `ended` with no tokens and still has its client ID. The same holds for each of the other five codes of `REFRESH_REFUSALS`, written out in the test: `invalid_refresh_token`, `token_expired`, `refresh_token_expired`, `refresh_token_invalidated`, `refresh_token_reused`. (b) `invalid_client`: `Ended(ClientDropped)`; the client ID is gone. (c) The fake's closure replaces the record file with a `signed_out` record, written as plain JSON, and then answers `invalid_grant`: the result is `Ended(Refused)` and the file's bytes are the `signed_out` ones. (d) The closure replaces it with a `signed_in` record holding another refresh token: that record is untouched.
- `an_unknown_refresh_error_clears_nothing` (spec): a 500; a 500 whose body holds `error: "invalid_grant"`; a 400 with `error: "something_new"`; a 503 with `subscription_sharing_usage_unavailable`; a 200 that is not JSON; a 302; an answer delayed past the client's timeout (a client built with `IssuerClient::with_timeout` and 200 ms); and a lock held by another guard, with a lock wait of 100 ms passed to `refresh_within`. Each is `Transient` and the file's bytes are unchanged.
- `a_refreshed_grant_that_cannot_be_written_is_revoked_after_the_lock_is_released`: make the write fail (plant a directory at the temporary's name, as step 1's forget test does). The result is `Transient`, the record's bytes are unchanged, and exactly one revocation request carries the new refresh token and the account's client ID, sent after the lock is free (a concurrent `lock` with a short wait succeeds while the revocation is held).
- `a_slow_revocation_after_a_malformed_refresh_does_not_hold_the_lock`: a `signed_in` record whose token is due. The token endpoint answers 200 with an `access_token`, the `refresh_token` `fake-refresh-left` and no `expires_in`. The fake holds the revocation of `fake-refresh-left` for two seconds (`revocation_held`). One task calls `refresh_within`. The test waits for the fake's signal: the leftover's revocation request has arrived and is not yet answered. Then the test calls `sign_out_within` (Task 2e.3) with a lock wait of 300 ms, on the same directory, with its own `IssuerClient`. The sign-out returns `Removed { revoked: Some(true) }`, and the record is `signed_out` with no tokens. A sign-out that had to wait for the refresh would have failed with `LockTimeout` and left the tokens in the file. Then the refresh task ends: its result is `Transient`, and it wrote nothing, so the record is still the `signed_out` one. The revocation endpoint received `fake-refresh-left` exactly once, with `token_type_hint=refresh_token` and the account's client ID. Neither the `Display` nor the `Debug` of the refresh error holds `fake-refresh-left`. A second, quick run with no hold: a malformed answer with no `refresh_token` is `Transient` and the revocation endpoint received nothing.
- `two_processes_refreshing_make_one_refresh_request` (spec): two tasks call `refresh_within` at once on the same directory, each with its own `IssuerClient`, as two processes would. The lock is per open file (step 1, Task 3), so the two calls exclude each other. The fake delays its answer by 200 ms. The token endpoint received exactly one request. Both calls return the same new access token. Then `Why::Rejected` with the old access token returns the new one and makes no request; `Why::Rejected` with the new one makes one.
- `a_refresh_that_loses_the_plan_scope_disables_plan_usage`: the result is `Ended(PlanUsageWithdrawn)`; the record is `signed_in` with `plan_usage` false and the new tokens. A later `refresh` is `Ended(NotSignedIn)` with no request.
- `a_record_not_signed_in_for_the_launch_account_makes_no_request`: `signed_out`, `ended`, `none`, no record, and `signed_in` for another `sub`. Also a `signed_in` record for the launch account whose account has no entry in `clients`: the result is `Ended(ClientDropped)`. In every case the fake received nothing and the bytes are unchanged.
- `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed` (spec), parts (a) to (c). (a) A record whose `issuer` is another host: `refresh` is `Store(ForeignIssuer)` and no server got a request. (b) The token endpoint answers 302 to a second mock server: `Transient`; the second server got no request; the record is unchanged. (c) A discovery document whose token endpoint is on the second server: `Transient`; the second server got no request. Part (d) needs `sign_out` and is added to this same test in Task 2e.3. This task's run command passes without it.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::refresh chatgpt::token`. The new test calls `sign_out_within`, so it is written with Task 2e.3 and passes after it; this task's run command passes without it, as it does without part (d) of the last test.

**Token safety.** Stored tokens are learned in step 2, before the first request, and again after the re-read in step 5. New tokens are learned inside `token::request`. A refresh token from an answer that is not a grant reaches `refresh_within` only inside a `Leftover`: it cannot be printed, copied, stored or read there, and it is sent to revocation after the lock is released. The refresh token travels only in a POST body, only to a URL that passed `owns`, through a client that follows no redirect. `Access` has no `Debug`. `RefreshError` holds no token. A refused refresh cannot erase a sign-out or a newer sign-in, so it cannot strand a live token outside a `signed_in` record. A record with no client ID has a defined answer and sends nothing.

### Task 2e.3: sign-out

**Files:** `flow.rs`, and `refresh.rs` for one test.

**Builds on:** `token::revoke` (2c); `revocation_answer_after` in the fake (2d); `store::lock_within` and `store::LOCK_WAIT` (`store.rs:331`, `24`); `Locked::load` (`store.rs:375-378`); `Locked::sign_out` (`store.rs:409-420`), which returns the tokens it removed so the caller can compare them with the ones it revoked. It returns the tokens only, not the client ID they were issued to; step 3 below gets that from a load under the same lock.

**Change.**

- `enum SignOut { NoSignIn, Removed { revoked: Option<bool> } }`. `revoked` is `None` when the record held no tokens (an `ended` sign-in).
- `async fn sign_out(ctx: &Ctx<'_>) -> Result<SignOut, StoreError>`. It calls the one function that does the work, `sign_out_within(ctx, lock_wait: Duration)`, with `store::LOCK_WAIT`. That function is `pub(super)`: visible inside the `chatgpt` module and nowhere else, because the test in `refresh.rs` calls it and a sibling module's tests cannot reach a private function. A test passes a short lock wait. The steps of `sign_out_within`:
  1. Plain load. An unreadable record is returned as its error; nothing is revoked or written (spec 8). No record or a `none` record: `NoSignIn`.
  2. If it holds tokens: learn them, then revoke the refresh token with the account's client ID. A missing client ID or a failed discovery counts as not revoked. No lock is held.
  3. Take the lock with `lock_within(.., lock_wait)`. A lock that cannot be taken in that time is returned as `LockTimeout`, and the tokens stay. Under that one lock, on one blocking task (D21): first call `Locked::load`, and capture from it the account's `sub` and that account's entry in `clients`; then call `Locked::sign_out`. Nothing can change the record between the two calls, so the captured client ID is the one the removed tokens were issued to. Release the lock. Either way the tokens are now removed. No request is made while the lock is held: step 2 comes before it and step 4 after it.
  4. If the removed refresh token is not the one revoked in step 2, a refresh or a switch ran in between: learn the removed tokens and revoke that refresh token too, **with the client ID captured in step 3, never the one of step 1.** After a switch the two differ, and the issuer would not revoke the new account's token for the old account's client. With no client ID captured in step 3 there is nothing to send, and it counts as not revoked. `revoked` is true only when the token that was removed was revoked.

  **`Locked::sign_out` is not changed.** It is merged code from step 1, and its tests compare what it returns with the record's tokens (`store.rs:697`, `715-725`). It could have been made to return the client ID as well. The load under the same lock gives the same guarantee, changes no merged code, and keeps step 1's tests as they are. So `store.rs` does not change in this part.

**Tests:**

- `sign_out_revokes_then_removes_and_says_which`: over a `signed_in` record: the revocation form holds the refresh token, the hint and the client ID; the record is `signed_out` with no tokens, with `clients` and the account kept; `host-id` is unchanged; the result is `Removed { revoked: Some(true) }`. With revocation answering 503 four times the record is the same and the result is `Some(false)`. Over an `ended` record: `Removed { revoked: None }` and no request. Over no record: `NoSignIn`.
- `a_token_rotated_during_sign_out_is_revoked_too`: the closure of `revocation_answer_after` writes a record with a new refresh token before answering. Both refresh tokens reached the revocation endpoint, and the record ends `signed_out`.
- `a_switch_during_sign_out_revokes_the_new_tokens_with_their_own_client_id`: over a `signed_in` record for `first`, with `first`'s client ID. The closure of `revocation_answer_after` writes what a switch would: a `signed_in` record for `second`, with another token pair, and `clients` holding both accounts' IDs. The revocation endpoint received two requests. The first holds `first`'s refresh token and `first`'s client ID. The second holds `second`'s refresh token and `second`'s client ID, and no request pairs `second`'s token with `first`'s client ID. The record ends `signed_out` with no tokens, and the result is `Removed { revoked: Some(true) }`. A second run, where the record the closure writes has no entry in `clients` for `second`: the revocation endpoint received only the first request, the record ends `signed_out` with no tokens, and the result is `Removed { revoked: Some(false) }`.
- `a_slow_revocation_after_a_malformed_refresh_does_not_hold_the_lock`, in `refresh.rs`: described in Task 2e.2. It is completed here, because it calls `sign_out_within`.
- `sign_out_refuses_an_unreadable_record_and_revokes_nothing`: for each unreadable file, the error is returned, the bytes are unchanged, and the fake received nothing.
- `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed` (spec), part (d), added to the test in `refresh.rs` that Task 2e.2 wrote. The same three cases for `sign_out` and the revocation endpoint: a record whose `issuer` is another host is returned as `ForeignIssuer` and no server got a request; a revocation endpoint that answers 302 to a second mock server; a discovery document whose revocation endpoint is on the second server. In the last two the second server got no request, the tokens are still removed, and the result says revocation failed.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::flow chatgpt::refresh`.

**Token safety.** The tokens are learned before the revocation request. The result holds only booleans. The tokens that `Locked::sign_out` returns are compared and dropped. A token removed after a switch is revoked with the client ID read under the same lock as the removal, so it is not left live for want of the right ID. Removal does not wait on the network: a failed revocation still clears the file. And no other part of this step holds the lock across a revocation, so a sign-out is not kept from the lock for longer than one refresh request.

## 2e verification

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

**Sandbox limits: left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full; any `chatgpt::` test the sandbox could not run for want of a loopback socket, listed by name. After 2e merges, the first live run by the owner confirms every row of "Protocol facts", settles the rows marked "to verify", the form of `earliest_refresh_at` (D9) and decision D11, and is the time for the lead to rule on "Differences from OpenAI's pages"; that run needs the commands of step 5.

## 2e: out of scope

- Everything in "Out of scope for all of step 2" at the end of this plan.
- Any change to `sign_in`, the listener, the ID token check or the guard tests.
- Any change to `issuer.rs` outside its tests module, to `store.rs`, to the manifests or to the lock file.

## 2e: how the reviewer checks it

1. `REFRESH_REFUSALS` holds the six codes of cell 3 of the integrator's table, letter for letter, and is the only list that can end a sign-in, with `invalid_client`. `refresh_grant` sends `resource` and no `scope`.
2. In `refresh_within`: discovery comes before the lock; the record is loaded again under the lock; the lock is held across the one refresh request and nothing else on the network; a transient path writes nothing. On every failure of `refresh_grant` the guard is dropped before `Leftover::revoke` is called, and that call is on every failure path. Move the call to before the guard is dropped for a moment: `a_slow_revocation_after_a_malformed_refresh_does_not_hold_the_lock` fails, with `LockTimeout` from the sign-out. Restore it. Replace the call with `let _ = leftover;` for a moment: the same test fails, because the revocation endpoint received nothing. Restore it. `refresh_grant` calls `revoke` nowhere. `refresh_within` is the only private entry, and `refresh` only calls it. It takes a clock and reads it in steps 3, 5 and 7; no `Timestamp` read before discovery, the lock wait or the request is used after it. Read the clock once at the top for a moment: `the_refresh_times_are_read_when_the_grant_arrives` and `the_second_look_under_the_lock_uses_a_fresh_time` fail. Restore it.
3. Comment out the re-read in step 5: `two_processes_refreshing_make_one_refresh_request` fails with two requests. Restore it.
4. `end_if_holds` (from 2c) is the only code that writes `ended`, and `store.rs` has no change in this part. Case (c) of `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out` leaves the `signed_out` bytes in place.
5. A `signed_in` record with no client ID for its account gives `Ended(ClientDropped)` with no request and no write. No path sends an empty `client_id`.
6. `refresh` and `sign_out` take `&Ctx`, so they can reach only the issuer their `IssuerClient` was built with; neither reads a URL from the record.
7. `Access` has no `Debug`. `RefreshError` and `SignOut` hold no token.
8. `sign_out` removes the tokens whether or not revocation succeeded, and writes nothing over an unreadable record. `sign_out_within` is its only other entry, `pub(super)` and called outside `flow.rs` only by the one test in `refresh.rs`, and it makes no request between taking the lock and releasing it. Its second revocation uses the client ID loaded under the same lock as `Locked::sign_out`, in one blocking task with no release between the two calls. Point it at the client ID of step 1 for a moment: `a_switch_during_sign_out_revokes_the_new_tokens_with_their_own_client_id` fails. Restore it. `Locked::sign_out` and its step 1 tests are unchanged.
9. The four spec tests of this part exist under their names in `refresh.rs`, and `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed` has all four parts. With 2b and 2d, all fourteen step 2 tests of the spec now exist, as the table "Where each spec test lives" says.
10. The two guard tests still pass and cover `refresh.rs`. `IssuerClient::with_timeout` is inside the tests module of `issuer.rs`. No manifest, lock or policy change. `fusor --help` is unchanged.
11. Nothing under "2e: out of scope" appears in the diff.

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
- Turning plan usage back on. Step 2 builds only the two pieces it needs: the granted-scope check (`has_plan_scope`, at sign-in and at each refresh) and the `reconsent` option that adds `prompt=consent`. The `--reconsent` flag, the message that offers it and the prompt in a running session belong to steps 5 and later. `force_reconsent=true` is never sent: the pages allow it only after OpenAI confirms it for the integration.
- The errors of a plan request (`subscription_sharing_*`, `chatpass_v2_*`, and an answer whose body is `{"detail": ...}`). They belong to the provider, in step 3. Step 2 meets such a code only as an unknown token-endpoint error, which is transient.
- Another form of host identifier (a key thumbprint or `did:key:`), the two optional hints (`id_token_hint`, `login_hint`), and any import of credentials from another program.
- Cost, the prompts, the settings key, the schema bump.
- README, `SECURITY.md`, `docs/headless.md` and the changelog: nothing a person can reach changes.
- Any change to `fusor-secrets`, `fusor-git` or `fusor-tools`. Step 2 only calls `Scanner::learn`.
- A cache of endpoints or keys on disk. A device-code flow. A keychain.
- Any real request to an OpenAI host, in a test or by hand.
