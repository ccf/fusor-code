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

## Costs

Each completed model turn is logged with its cost at the prices in effect when
it ran, and `fusor stats` and `fusor -p --output-format json` add those costs
up. A request that failed after the API started billing it logs its usage but
no cost, so those attempts are priced from the current price table when the
stats are read. If a price changed in between, their cost reflects the new
price.

## Security notes

Fusor reads your Anthropic key from `ANTHROPIC_API_KEY`. Commands the agent runs
never get it: they start with provider keys and secret-named variables removed
from their environment.

A command can still try to read the key from Fusor's own process. On Linux,
Fusor marks itself non-dumpable at startup, so other processes running as you,
the agent's commands included, cannot read `/proc/<pid>/environ` or its memory.
macOS has no equivalent: `ps eww <pid>` shows another process's starting
environment to any process of the same user, and nothing Fusor does after it
starts can hide it. On macOS, treat any command the agent may run as able to
read the key, and use a key with a spend limit you can live with.

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
