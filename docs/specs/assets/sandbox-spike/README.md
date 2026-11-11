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
| `probe.sh` | The checks run inside the sandbox |
| `linux/run-probe.sh` | Sets up a task, cache and outside directory in a container and runs `probe.sh` |
| `linux/Dockerfile.ubuntu` | Ubuntu 24.04 with `bubblewrap`, `curl` and `python3` |
| `linux/docker-seccomp-bwrap.py` | Docker's default seccomp profile plus one rule for bubblewrap |
| `linux/environ-leak.sh`, `macos/procargs-leak.py` | Can the sandboxed command read the harness's environment? |
| `linux/podman-rows.sh` | The rootless Podman runs |
| `results.txt` | Output of every run the spike documents |

## Running it

macOS:

```sh
CARGO_TARGET_DIR=/tmp/sbx cargo build --release
mkdir -p /tmp/w/task /tmp/w/cache /tmp/w/outside
echo in > /tmp/w/task/input.txt; echo pkg > /tmp/w/cache/pkg.txt; echo s > /tmp/w/outside/secret.txt
cp probe.sh /tmp/w/task/ && cd /tmp/w/task
/tmp/sbx/release/fusor-sbx run --task . --cache ../cache --allow example.com -- \
  /bin/sh ./probe.sh /private/tmp/w/cache /private/tmp/w/outside example.com example.net
```

Linux, in Docker (build the binary in `rust:1-bookworm`, copy it, `probe.sh` and `linux/run-probe.sh` into one directory, and mount that directory at `/opt/spike`):

```sh
docker build -t fusor-spike18-ubuntu:24.04 -f linux/Dockerfile.ubuntu linux
docker run --rm --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
  -v "$PWD/opt:/opt/spike:ro" -u ubuntu fusor-spike18-ubuntu:24.04 /opt/spike/run-probe.sh
```

On the spike machine the local resolver could not resolve Ubuntu's mirrors, so the image was built with `docker run --dns 1.1.1.1` and `docker commit` instead of `docker build`.

## Spike-only switches

- `FUSOR_SBX_PRINT_PROFILE=1` (macOS) prints the generated Seatbelt profile.
- `FUSOR_SBX_PROFILE_APPEND=FILE` (macOS) appends rules to the profile, for experiments.
- `FUSOR_SBX_PROC=bind` (Linux) binds the outer `/proc` read-only instead of mounting a fresh one.
- `FUSOR_SBX_NO_SECCOMP=1` (Linux) skips the seccomp filter, as a negative control.
- `FUSOR_BWRAP=PATH` (Linux) selects the `bwrap` binary (default `/usr/bin/bwrap`).
