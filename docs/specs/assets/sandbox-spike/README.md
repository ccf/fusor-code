# Sandbox spike prototype

Prototype for [the sandbox spike](../../2026-11-11-sandbox-spike.md). It is not part of the Fusor workspace and is not built by CI.

`fusor-sbx run --task DIR [--read DIR]... [--cache DIR]... [--allow HOST]... -- CMD...` runs a command with:

- reads limited to the task directory, `--read` toolchain directories, `--cache` directories and fixed system paths;
- writes limited to the task directory;
- no network, except an HTTP CONNECT proxy in the `fusor-sbx` process that admits only `--allow` hosts on port 443.

| File | What it is |
|---|---|
| `src/proxy.rs` | The CONNECT proxy and its hostname allowlist, with unit tests |
| `src/macos.rs` | The Seatbelt profile and launcher |
| `src/linux.rs` | The bubblewrap launcher, the in-sandbox relay and the seccomp filter |
| `probe.sh` | The checks run inside the sandbox; each failing check must show its expected error, and a check with nothing to test reports SKIP |
| `run-probe.sh` | Sets up a task, a cache with planted credentials, an outside directory with a secret and a Unix socket, a host loopback listener and inherited fds 7 and 1500, then runs `probe.sh` (macOS and Linux) |
| `linux/Dockerfile.ubuntu` | Ubuntu 24.04 with `bubblewrap`, `curl` and `python3` |
| `linux/docker-seccomp-bwrap.py` | Docker's default seccomp profile plus one rule for bubblewrap |
| `linux/environ-leak.sh`, `macos/procargs-leak.py` | Can the sandboxed command read the harness's environment? |
| `macos/tiocsti.py` | Tries to inject keystrokes into the controlling terminal with `TIOCSTI`; run it under a pty |
| `linux/tiocsti-control.sh` | `TIOCSTI` on the container's pty without the sandbox, plus the kernel's `legacy_tiocsti` setting |
| `linux/podman-rows.sh` | The rootless Podman runs (round 0; uses the round-0 runner) |
| `linux/process-vm-control.sh` | `process_vm_readv` against a sibling and the relay, with and without the filter |
| `results.txt` | Output of every run the spike documents |

## Running it

macOS:

```sh
CARGO_TARGET_DIR=/tmp/sbx cargo build --release
sh run-probe.sh /tmp/sbx/release/fusor-sbx ./probe.sh
```

Linux, in Docker: build the binary in `rust:1-bookworm`, copy it, `probe.sh` and `run-probe.sh` into one directory, and mount that directory at `/opt/spike`.

```sh
docker build -t fusor-spike18-ubuntu:24.04 -f linux/Dockerfile.ubuntu linux
docker run --rm --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
  -v "$PWD/opt:/opt/spike:ro" -u ubuntu fusor-spike18-ubuntu:24.04 \
  /opt/spike/run-probe.sh /opt/spike/fusor-sbx /opt/spike/probe.sh
```

On the spike machine the local resolver could not resolve Ubuntu's mirrors, so the image was built with `docker run --dns 1.1.1.1` and `docker commit` instead of `docker build`.

## Spike-only switches

- `FUSOR_SBX_PRINT_PROFILE=1` (macOS) prints the generated Seatbelt profile.
- `FUSOR_SBX_PROFILE_APPEND=FILE` (macOS) appends rules to the profile, for experiments.
- `FUSOR_SBX_PROC=bind` (Linux) binds the outer `/proc` read-only instead of mounting a fresh one. It also drops `--disable-userns`, which needs a writable `/proc/sys`.
- `FUSOR_SBX_NO_SECCOMP=1` (Linux) skips the seccomp filter, as a negative control.
- `FUSOR_SBX_RELAY_DUMPABLE=1` (Linux) leaves the relay dumpable, as a negative control for the `/proc/<relay>/mem` check.
- `FUSOR_SBX_NO_CLOSE_RANGE=1` (Linux) skips `close_range` and walks `/proc/self/fd` instead, to exercise the fallback.
- `FUSOR_BWRAP=PATH` (Linux) selects the `bwrap` binary (default `/usr/bin/bwrap`).
