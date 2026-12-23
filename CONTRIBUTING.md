# Contributing to Fusor

## Setup

1. Install [rustup](https://rustup.rs). The toolchain and components pinned in
   `rust-toolchain.toml` are installed on first build.
2. Install cargo-deny for the dependency checks: `cargo install cargo-deny --locked`.
3. Enable the repository's git hooks:

   ```sh
   git config core.hooksPath .githooks
   ```

   The pre-commit hook runs `cargo fmt --all --check` and
   `cargo clippy --workspace --all-targets -- -D warnings`. Fix what it reports
   rather than bypassing it with `--no-verify`.

## Checks

CI runs these on Linux and macOS for every pull request and every push to `main`:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked -p fusor-tui --features test-rig --test terminal
cargo deny check
```

It also runs clippy with the terminal-rig feature on, the cgroup tests on Linux, and
`node --test npm/*.test.js` for the npm launcher.

`cargo deny check` covers advisories as well as licences, so a newly published advisory
fails every open pull request until it is fixed or ignored in `deny.toml` with a reason.

A change that touches only prose (`README.md`, `CHANGELOG.md`, `CONTRIBUTING.md`,
`SECURITY.md`, `docs/`, the licence files) or `install.sh` skips the build and the full
suite and runs only the tests that read prose files, on Linux. Any other file counts as
code, including other top-level Markdown files and the Markdown under `crates/`, which is
compiled in.

The Linux job runs on GitHub's Ubuntu 24.04 runner unless the repository variable
`CI_RUNNER_LINUX` names a self-hosted runner class. The macOS tests are split over three
jobs that run side by side, and `check (macos-latest)` passes when all three do. The
release workflow always uses GitHub's runners.

Dependencies must be licensed under Apache-2.0, MIT, BSD-2-Clause,
BSD-3-Clause, ISC, Unicode-3.0 or Zlib. `deny.toml` rejects anything else.

## Workflow

- Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).
- Every change lands through a pull request from a branch off an up-to-date
  `main`.
- Write the failing test first, then the code that makes it pass.
- Fusor supports macOS and Linux only. Do not add Windows code paths.
- Build from public documentation only.
- Coding agents, and the people running them, also read [AGENTS.md](AGENTS.md).

## Licence

By contributing, you agree that your contributions are licensed under the
Apache License, Version 2.0.
