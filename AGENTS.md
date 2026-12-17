# AGENTS.md

Guidance for coding agents, and the people running them, who work in this repository.
[CONTRIBUTING.md](CONTRIBUTING.md) is the source for setup, checks and workflow. This file
adds what an agent needs on top.

## What this is

Fusor is a terminal coding agent written in Rust that delegates work to other models. It is
a Cargo workspace (`crates/*`, edition 2024, toolchain pinned in `rust-toolchain.toml`). It
supports only macOS and Linux. Do not add Windows code paths.

Crates:

- `fusor-protocol`: messages, events and task types shared by all crates. The leaf crate: it
  depends on no other workspace crate.
- `fusor-config`: configuration, instructions and trust settings, including configs in
  Claude Code format.
- `fusor-secrets`: secret detection and redaction, with no I/O.
- `fusor-git`: the harness repo, task checkouts and change capture.
- `fusor-policy`: the permission policy that every tool call passes through.
- `fusor-provider`: model clients (Anthropic, OpenAI, OpenRouter), streaming and pricing.
- `fusor-store`: the append-only session store.
- `fusor-tools`: the file, search and shell tools.
- `fusor-agent`: the lead agent loop, prompts and context management.
- `fusor-supervisor`: the delegation supervisor: task state machine, review and integration.
- `fusor-tui`: the interactive terminal chat.
- `fusor-code`: the `fusor` binary and its command-line interface.
- `fusor-sandbox`: the pure layer of the command sandbox policy (not published).
- `fusor-eval`: the evaluation harness (not published).

## Setup

    git config core.hooksPath .githooks
    cargo install cargo-deny --locked

## Checks

The pre-commit hook runs:

    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

Fix what it reports rather than bypassing it with `--no-verify`.

CI runs on Linux and macOS for every pull request and every push to `main`:

    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
    cargo test --locked --workspace
    cargo test --locked -p fusor-tui --features test-rig --test terminal
    cargo deny check
    node --test npm/*.test.js

On Linux it also runs the cgroup tests in a delegated cgroup. A change that touches only
`README.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `SECURITY.md`, `LICENSE`, `NOTICE`,
`install.sh` or `docs/` runs only the tests that read prose. Markdown under `crates/` is
compiled in and counts as code.

While iterating, run the narrow form:

    cargo test --locked -p <crate>
    cargo test --locked -p <crate> --test <file>

The terminal tests start a real `fusor` in a pty for each test. On a slow or busy machine,
add `-- --test-threads=2`, as the release workflow does. Tests whose names end in `_in_tmux`
skip themselves when tmux is not installed. Tests marked `#[ignore]` call live APIs, need
Docker, are helpers that other tests start, or are too slow for every run (a brute-force
check in `fusor-policy`, run with `--ignored`); CI does not run them.

## Conventions the tree follows

- Write the failing test first, then the code that makes it pass.
- Build from public documentation only.
- Clippy runs with `-D warnings`, with and without the test-rig features.
- Crates take their dependencies from `[workspace.dependencies]` in the root `Cargo.toml`.
  Every dependency must pass `cargo deny check`, which allows only the licences listed in
  CONTRIBUTING.md.
- Tests use local mock servers (`wiremock`) and scripted providers. Live calls are only in
  `#[ignore]` tests. Test keys are fakes such as `sk-ant-test-key`, and CI scans the tree
  for secrets.
- Test-only hooks sit behind each crate's `test-util` feature, and scripted terminal
  responses behind `test-rig`.

## Files with tests that pin them

- Request pins: `crates/fusor-provider/tests/request_pin.rs` and `openai_key_pin.rs`, with
  `tests/fixtures/request_pin.jsonl` and `tests/fixtures/openai/key_requests.jsonl`, hold
  request bytes captured from the builders. If they fail, the change altered what goes on
  the wire.
- `crates/fusor-provider/tests/fixtures/anthropic/` is recorded from the live API by the
  ignored tests in `tests/anthropic.rs`, which scrub account data as they write.
- Some tests read source or prose and fail on a forbidden pattern, for example:
  - `crates/fusor-tui/src/banner.rs` pins the README's startup picture
    (`docs/assets/fusor-startup.svg`) to the launch banner: its last frame must hold the
    banner as the program draws it, and the picture must fetch and run nothing;
  - `crates/fusor-supervisor/tests/machine.rs` reads the architecture spec and SECURITY.md;
  - `crates/fusor-code/src/chatgpt/mod.rs` requires the module's `deny` lint attribute,
    forbids printing, logging, panics, unwraps and starting processes in the module's
    production code, and allows only the `testdata/` subdirectory, which is left out of the
    published crate.
- A new test that reads a file outside `crates/` must be added to the "Tests that read
  prose" step and its list in `.github/workflows/ci.yml`.

## Where things live

- `CHANGELOG.md` keeps unreleased changes under `## [Unreleased]`, written for people who use
  Fusor or script against it.
- User-facing docs are `README.md` and `docs/*.md`. Design specs (`docs/specs/`) and plans
  (`docs/plans/`) are working documents named `YYYY-MM-DD-<topic>.md`.
- Version bumps and tags are release steps, described in `docs/releasing.md`.
- Report vulnerabilities privately, as SECURITY.md describes.
