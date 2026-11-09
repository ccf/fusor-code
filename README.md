# Fusor

Fusor is a terminal coding agent. A frontier lead model plans the work and
delegates token-heavy tasks, such as searching, reading and summarising, to
cheaper sidekick models, so a session costs less without giving up the lead
model's judgement.

Fusor supports parsing and importing configs already in Claude Code format,
such as settings, `CLAUDE.md` instructions and plugin marketplaces.

## Status

Pre-alpha. Milestone M0 is in progress: a headless, lead-only agent that runs
one session against the Anthropic Messages API with every cost logged. Nothing
here is stable yet, and there are no releases.

Fusor runs on macOS and Linux only.

## Building

Fusor is written in Rust. Install [rustup](https://rustup.rs); the toolchain
pinned in `rust-toolchain.toml` is installed on first build.

```sh
git clone https://github.com/ccf/fusor-code.git
cd fusor-code
cargo build --release
./target/release/fusor --version
```

To run the checks CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check licenses
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow.

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
