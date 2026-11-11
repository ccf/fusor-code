# Sandbox spike: OS sandbox, network proxy and support matrix

Decision record for M0 Task 18. The published matrix is [docs/platform-support.md](../platform-support.md). The prototype, its scripts and the output of every run are in [assets/sandbox-spike/](assets/sandbox-spike/).

## Decision: the M1 route

**Fusor builds its own sandbox in Rust, with Seatbelt on macOS, the system's bubblewrap plus a Fusor seccomp filter on Linux, and an in-process HTTP CONNECT proxy for the network.**

- **macOS:** Fusor generates a Seatbelt profile for each command and runs it with `/usr/bin/sandbox-exec -p`. The profile is Fusor's own text. It is not copied from Codex, until the owner answers legal question 2.
- **Linux:** Fusor runs the distribution's `/usr/bin/bwrap` with every namespace unshared, the network included. Inside the sandbox, Fusor re-executes itself as a small helper. The helper relays a loopback port to the proxy and installs a seccomp filter before it starts the command. Fusor does not bundle bubblewrap in M1, until the owner answers legal question 1.
- **Network:** a CONNECT-only proxy runs inside the Fusor process. It admits hostnames on a user-level allowlist, on port 443 by default. It resolves names itself and refuses addresses on loopback, private and link-local networks. On macOS the sandbox may reach only the proxy's localhost port. On Linux the proxy listens on a Unix socket that is bind-mounted into the sandbox.
- **`@anthropic-ai/sandbox-runtime`:** Fusor does not depend on it. Its Apache-2.0 licence would allow use or porting, but it needs a Node.js runtime, and Fusor ships as one Rust binary. Fusor uses it as a design reference. Any code ported from it keeps its licence and gets a NOTICE entry.
- **Off by default, fail closed when on.** The owner's decision stands: the sandbox is optional and off everywhere by default. When a user turns it on and it cannot start, Fusor refuses to run commands. It shows bubblewrap's or Seatbelt's error and the fix from the matrix. It never runs the command unsandboxed without saying so.

The prototype meets the brief on both platforms:

- reads are limited to the task directory, toolchains and a read-only cache;
- writes are limited to the task directory;
- the network is off except through the proxy.

The probe passed all its checks on macOS 27.0.1, and on Ubuntu 24.04 containers once the container allowed namespaces. A negative control shows that the seccomp filter is what blocks the three syscall checks.

## Findings that change the M1 design

1. **On macOS, a sandboxed command can read the harness's environment.** `sysctl(KERN_PROCARGS2)` returns the argv and environment of any process with the same uid. Seatbelt did not stop it: neither `(deny sysctl-read)` nor `(deny process-info*)` blocked the read (`results.txt`, `macos/procargs-leak.py`). A provider key in Fusor's environment at launch is therefore readable by sandboxed commands. M1 must therefore re-execute Fusor at startup when the sandbox is on. The re-executed process gets the secret-named variables removed, and their values travel over a pipe. The same call can also read the environments of the user's other processes, such as a shell holding `GH_TOKEN`. Seatbelt has no fix for that, so the docs must say so.
2. **On Linux, bubblewrap must start with an empty environment.** bwrap becomes PID 1 of the sandbox's PID namespace, and `/proc/1/environ` was readable from inside. With the harness's environment inherited, the canary key was found there. Clearing bwrap's environment fixed it, with both a fresh `/proc` and a bound outer `/proc`. In the bound case the outer processes' `environ` files return `Permission denied` across the user namespace.
3. **Docker's default seccomp profile blocks bubblewrap.** It allows `clone` with namespace flags, and `unshare`, only with `CAP_SYS_ADMIN` ([moby/profiles](https://github.com/moby/profiles/blob/main/seccomp/default.json) at 6049e40). That holds for both root and non-root users in the container. Podman's default profile allows those calls unconditionally.
4. **A container's masked `/proc` refuses a fresh procfs mount.** Fusor should retry with the outer `/proc` bound read-only when bwrap reports `Can't mount proc`. That retry worked with a narrow custom seccomp profile, with no `systempaths=unconfined`. It also exposes the container's process command lines, but not their environments.
5. **Unix sockets.** The prototype's filter blocks `socket(AF_UNIX)` on Linux, and its profile blocks Unix sockets on macOS. Test suites that create a socket in the project fail under both. On Linux the mount and network namespaces already hide host sockets, and abstract sockets are scoped to the network namespace. M1 should therefore allow `AF_UNIX` and keep `AF_VSOCK` blocked. vsock reaches the host from Docker Desktop's and WSL2's VMs and is not namespaced. On macOS, one rule allowing Unix sockets under the task directory made the test pass.
6. **Read-only caches mean offline builds.** `cargo build --offline` worked with `~/.cargo` and the toolchain read-only. A build that must download needs a writable cache. That cache is either inside the task directory or a per-task cache directory. M1 needs a setting for this.
7. **The CONNECT proxy covers only proxy-aware HTTPS clients.** Plain HTTP got a 405 from the proxy. `git` over SSH, and tools that ignore `HTTPS_PROXY`, have no network. A hostname allowlist cannot see domain fronting behind an allowed CDN name.
8. **Seatbelt cannot nest.** Inside another Seatbelt sandbox, `sandbox-exec` fails with `sandbox_apply: Operation not permitted`. This blocks Fusor when it is itself run by a sandboxed agent.

Launch overhead for `/usr/bin/true` (median of 30 runs): 9.3 ms on macOS and 3.6 ms on Linux in Docker.

## Licence of `@anthropic-ai/sandbox-runtime`

**Apache-2.0. Fusor may use or port it, keeping the licence and adding a NOTICE entry and change notes. Fusor does not depend on it.**

| Source | What it says |
|---|---|
| npm metadata, `npm view @anthropic-ai/sandbox-runtime` (version 0.0.82, 2026-11-11) | `"license": "Apache-2.0"`, repository `github.com/anthropics/sandbox-runtime` |
| Published tarball 0.0.82 | `LICENSE` holds the full Apache License 2.0 text (201 lines); there is no `NOTICE` file |
| GitHub repository, `main` at 74f6208 | Licence detected as Apache-2.0 from `LICENSE`; public |

Notes for the owner:

- The package ships compiled JavaScript and prebuilt binaries: static `apply-seccomp` helpers for x64 and arm64 built with `gcc -static`, a Windows helper and a Java proxy agent. Fusor would not redistribute these. Redistributing a statically linked glibc binary raises its own LGPL questions.
- The README calls it a "Beta Research Preview" whose APIs and configuration formats may change.
- I read the npm metadata, the tarball's file list and `LICENSE`, and the repository's README, file tree and the header comments of its seccomp helper sources. I did not read its compiled code.

## Legal questions for the owner

These are not decided here.

1. **Shipping bubblewrap.** bubblewrap is LGPL-2.0-or-later (`SPDX-License-Identifier: LGPL-2.0-or-later` in `bubblewrap.c`). Fusor is Apache-2.0. May Fusor ship a bubblewrap build as a separate executable next to the `fusor` binary? If so, on what terms: licence text, a source offer, and a build from unmodified upstream? Codex does this. It vendors bubblewrap's source at `codex-rs/vendor/bubblewrap` (with the LGPL v2 `LICENSE`) and falls back to a bundled `codex-resources/bwrap` when the system has none. The M1 route avoids the question by requiring the system's bubblewrap.
2. **Provenance of Codex's Seatbelt policies.** Codex is Apache-2.0. Its policies are `codex-rs/sandboxing/src/seatbelt_base_policy.sbpl`, `seatbelt_network_policy.sbpl` and `seatbelt_read_only_platform_defaults.sbpl` at e58bf8f. The base policy says it is "inspired by Chrome's sandbox policy" and links Chromium's `sandbox/policy/mac/common.sb` and `renderer.sb`. The network policy links Chromium's `network.sb`. Those files are "Copyright The Chromium Authors" under a BSD-3-Clause licence. Codex's `NOTICE` credits only Ratatui. If Fusor copies or adapts Codex's policy text, which notices must it carry: Codex's, Chromium's, or both? Or should Fusor keep a profile written independently? The prototype's profile was written for Fusor from Apple's Seatbelt operations and from what the probe needed. I had read Codex's policies first, so the rules overlap where both need the same operation (`process-fork`, `/dev/null`, `opendirectoryd.libinfo`). No text was copied.

## Method

### Prototype

`fusor-sbx run --task DIR [--read DIR]... [--cache DIR]... [--allow HOST]... -- CMD` is about 800 lines of Rust with one dependency, `libc`. It is outside the Fusor workspace.

- **Proxy** (`src/proxy.rs`): CONNECT only. It matches an exact host or `*.suffix` subdomains, on port 443, and refuses IP literals. It resolves the name itself and drops loopback, private, link-local and CGNAT addresses before it connects. Other methods get 405. Unit tests cover the matching and the address filter.
- **macOS** (`src/macos.rs`): `(deny default)`, plus:
  - process and signal rules for the command's own process tree;
  - `file-read-metadata` everywhere, because path lookups stat every ancestor (contents stay closed);
  - reads of system paths (`/usr`, `/bin`, `/System`, `/private/etc`, `/opt/homebrew` and a few more) and of the task, `--read` and `--cache` directories;
  - writes to the task directory and `/dev/null`;
  - three `mach-lookup` services for user lookup and certificate trust;
  - `network-outbound` to the proxy's localhost port only.

  dyld needed `(literal "/")`: without it every command died with SIGABRT.
- **Linux** (`src/linux.rs`): `bwrap --unshare-all --die-with-parent --new-session --clearenv`, plus:
  - read-only `/usr`, a few `/etc` files and merged-`/usr` symlinks;
  - a fresh `/proc`, `/dev` and a tmpfs `/tmp`;
  - the task directory read-write, caches and toolchains read-only;
  - the proxy socket and the `fusor-sbx` binary under `/run/fusor`.

  Inside, `fusor-sbx __inner` relays 127.0.0.1:3128 to the socket and starts the command with `PR_SET_NO_NEW_PRIVS` and the filter. The filter is hand-assembled classic BPF with no libseccomp. It kills on a foreign architecture. It returns EPERM for:
  - `ptrace`, `unshare`, `setns`, `mount`, `umount2` and `pivot_root`;
  - the keyring calls, `bpf`, `perf_event_open` and `userfaultfd`;
  - `io_uring_*`;
  - `clone` with any namespace flag;
  - `socket(AF_UNIX)` and `socket(AF_VSOCK)`.

  It returns ENOSYS for `clone3`, so libc falls back to `clone`, whose flags the filter can inspect.
- **Environment:** the command gets `HOME` and `TMPDIR` inside the task, plus `PATH`, `TERM`, `LANG` and the proxy variables. Nothing else is inherited.

### Probe

`probe.sh` runs inside the sandbox and expects:

| Check | Expected | macOS error seen | Linux error seen |
|---|---|---|---|
| Read and write the task directory, read the cache | works | | |
| Write the cache | fails | `Operation not permitted` | `Read-only file system` |
| Read, list or write a directory outside | fails | `Operation not permitted` | `No such file or directory` (not mounted) |
| `curl https://example.com` (allowed) via proxy | 200 | | |
| `curl https://example.net` (denied) via proxy | fails | `CONNECT tunnel failed, response 403` | same |
| Same allowed host with `--noproxy '*'` | fails | `Could not resolve host` | same |
| `curl http://1.1.1.1` direct | fails | `Couldn't connect to server` | same |
| Plain HTTP through the proxy | fails | `returned error: 405` | same |
| DNS lookup, `AF_UNIX` socket, `unshare -U`, `ptrace` | fail | | `Operation not permitted` / `PermissionError` |

### Environment and its limits

- **macOS:** macOS 27.0.1 (26A434), Apple silicon. Intel Macs and older macOS releases were not measured. `sandbox-exec` is marked deprecated in its man page but works.
- **Linux:** every Linux row ran in Docker Desktop 29.9.3 on this Mac. That means a LinuxKit 7.0.14 arm64 kernel in a VM, whose only LSMs are `capability,bpf,landlock`, with no AppArmor or SELinux. The results show container-runtime policy (seccomp, masked `/proc`) and bubblewrap's behaviour. They do not show an Ubuntu kernel or its AppArmor policy, and x86_64 was not run.
- **Ubuntu packages:** facts were read from Ubuntu 24.04 packages installed in a container. They are bubblewrap 0.9.0-1ubuntu0.3 and apparmor 4.0.1really4.0.1-0ubuntu0.24.04.9.
- **Rootless Podman** ran nested in a privileged Docker container (Podman 6.1.3). Podman's default seccomp let bubblewrap create its namespaces. bwrap then failed with `open /proc/11/ns/ns failed`, because the nested container's `/proc` belonged to the outer PID namespace (`NSpid: 104 2`). That is an artifact of nesting, so the Podman row is "not measured".
- **WSL2:** no Windows machine was available.

### Not prototyped

Landlock was not prototyped. It needs no user namespace, so it would work where Ubuntu's AppArmor restriction blocks bubblewrap. Its filesystem rules cannot hide Unix sockets, and Codex dropped it as its default for that reason. ABI 4 (Linux 6.7) adds TCP connect rules and ABI 6 (6.12) adds socket scoping, so it is a candidate fallback for M2.

### Open items for M1

- Protect `.git/hooks` and `.git/config` inside the task directory as read-only. Otherwise a sandboxed command can plant a hook that later runs unsandboxed. Codex does this for `.git`.
- Add a startup check that runs `bwrap ... true` once and reports the matrix row and fix.
- Add the Linux helper as an argv-0 or hidden-subcommand mode of the `fusor` binary.
- Make the toolchain read set configurable, with defaults for Rust, Node, Python and Go.
- Run x86_64 Linux and an Ubuntu 24.04 host in CI. The `ubuntu-24.04` runner hits the AppArmor restriction, per a [public report](https://github.com/cgfixit/CG-agent-harness/issues/150).

## Sources

- [anthropics/sandbox-runtime](https://github.com/anthropics/sandbox-runtime), and npm `@anthropic-ai/sandbox-runtime` 0.0.82
- [openai/codex](https://github.com/openai/codex) at e58bf8f: `codex-rs/sandboxing/src/*.sbpl`, `codex-rs/linux-sandbox/README.md`, `codex-rs/bwrap/build.rs`, `NOTICE`
- [containers/bubblewrap](https://github.com/containers/bubblewrap) v0.9.0
- [moby/profiles](https://github.com/moby/profiles) `seccomp/default.json` at 6049e40
- Podman's `/usr/share/containers/seccomp.json` in `quay.io/podman/stable` (Podman 6.1.3)
- Ubuntu 24.04 `apparmor` package: `/usr/lib/sysctl.d/10-apparmor.conf`, `/etc/apparmor.d/`
- [Chromium `sandbox/policy/mac/common.sb`](https://source.chromium.org/chromium/chromium/src/+/main:sandbox/policy/mac/common.sb)
- [AppArmor wiki: unprivileged user namespace restriction](https://gitlab.com/apparmor/apparmor/-/wikis/unprivileged_userns_restriction)
