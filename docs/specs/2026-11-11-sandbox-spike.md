# Sandbox spike: OS sandbox, network proxy and support matrix

Decision record for M0 Task 18. The published matrix is [docs/platform-support.md](../platform-support.md). The output of every run is in [assets/sandbox-spike/results.txt](assets/sandbox-spike/results.txt). The prototype and its scripts are not merged; they are kept under the git tag `spike-18-sandbox-prototype` (`git show spike-18-sandbox-prototype:docs/specs/assets/sandbox-spike/README.md`). This version includes the fixes from the first review.

## Decision: the M1 route

**Fusor builds its own sandbox in Rust, with Seatbelt on macOS, the system's bubblewrap plus a Fusor seccomp filter on Linux, and an in-process HTTP CONNECT proxy for the network.**

- **macOS:** Fusor generates a Seatbelt profile for each command and runs it with `/usr/bin/sandbox-exec -p`. The profile is Fusor's own text, written independently. It is not copied from Codex or Chromium (legal decision 2).
- **Linux:** Fusor runs the distribution's `/usr/bin/bwrap` with every namespace unshared, the network included, and with `--as-pid-1` and `--disable-userns`. Inside the sandbox, Fusor re-executes itself as a small relay. The relay is non-dumpable. It forwards a loopback port to the proxy and installs a seccomp filter before it starts the command. Fusor does not bundle bubblewrap in M1. Bundling an unmodified upstream build is allowed later (legal decision 1).
- **Network:** a CONNECT-only proxy runs inside the Fusor process. It admits hostnames on a user-level allowlist, on port 443 by default. It resolves names itself and dials only global unicast addresses. It bounds each connection with a total deadline for the request head, one idle timeout shared by both directions of the tunnel, and a cap on concurrent connections. On macOS the sandbox may reach only the proxy's localhost port. On Linux the proxy listens on a Unix socket that is bind-mounted into the sandbox.
- **`@anthropic-ai/sandbox-runtime`:** Fusor does not depend on it. Its Apache-2.0 licence would allow use or porting, but it needs a Node.js runtime, and Fusor ships as one Rust binary. Fusor uses it as a design reference. Code ported from it would keep its licence header and be marked as changed. The package has no NOTICE file, so crediting it in Fusor's NOTICE is Fusor's choice, not an obligation.
- **Off by default, fail closed when on.** The owner's decision stands: the sandbox is optional and off everywhere by default. The cost of that choice is set out under "Where the route departs from the design extracts". When a user turns the sandbox on and it cannot start, Fusor refuses to run commands. It shows bubblewrap's or Seatbelt's error and the fix from the matrix. It never runs the command unsandboxed without saying so.

The prototype meets the brief on both platforms:

- reads are limited to the task directory, toolchains and a read-only cache;
- writes are limited to the task directory;
- the network is off except through the proxy.

The probe passed 23 of 23 checks on macOS 27.0.1 under a terminal. It passed 30 of 30 in an Ubuntu 24.04 container with a terminal (earlier rounds' counts for other configurations are in `results.txt`), in every configuration that let bubblewrap start. Negative controls show what each layer is responsible for:

- With the seccomp filter off, the `AF_UNIX`, `ptrace` and nested-namespace checks fail.
- With the relay left dumpable, its memory becomes writable.
- With both off, `process_vm_readv` into the relay succeeds.

## M1 requirements from the spike

Each item is shown by a run in `results.txt` unless it says otherwise. The prototype implements every item except 1, 9 and 10, only the deny-list part of 7, and only the Linux part of 13.

1. **Keep provider keys out of every exec-time environment on macOS.** `sysctl(KERN_PROCARGS2)` returns the argv and environment that any same-uid, non-Apple process was started with. No Seatbelt rule stopped it: neither `(deny sysctl-read)` nor `(deny process-info*)` blocked it (`macos/procargs-leak.py`).
    - When the sandbox is on and a secret-named variable is set, Fusor must re-exec itself in place at startup: `execve` of its own binary, same PID, with those variables removed and their values passed over a pipe. A child process or `unsetenv` is not enough, because the exec-time block keeps the old values. With the in-place exec, the canary disappeared from the harness's PID.
    - The leak is wider than Fusor. Every non-Apple process started from a shell that exported the key carries it. Examples are a pyenv `python3`, `node` and `cargo`. Apple platform binaries (`/bin/bash`, `/bin/sleep`) did not expose theirs. The canary showed up in a pyenv `python3` started from such a shell.
    - So the docs must recommend a credential file (mode 0600 under `~/.fusor`) or the login keychain over an exported variable.
2. **No process outside the seccomp filter may have memory the command can write.** The command runs with the same uid as the relay and as bwrap's init process. Neither of those is filtered, and this kernel has no Yama.
    - In the first version, `/proc/1/mem` (bwrap's init) opened for writing from inside the sandbox. A dumpable relay's memory did too. Either one lets the command run code without the filter.
    - The fix has three parts. The relay calls `prctl(PR_SET_DUMPABLE, 0)`. bwrap gets `--as-pid-1`, so it leaves no init process in the sandbox. The filter denies `process_vm_readv`, `process_vm_writev`, `pidfd_getfd` and `kcmp` alongside `ptrace`.
    - The probe's `unfiltered-mem-write-denied` check scans every process whose `Seccomp:` field is 0 and tries to open its memory for writing. It finds none.
    - Because the relay is PID 1, it must also reap orphaned children (see item 9).
3. **Block nested user namespaces twice.** bwrap's `--disable-userns` arrived in 0.8.0 (Ubuntu 24.04 ships 0.9.0). Fusor passes it from that version on, and the seccomp filter also denies namespace creation.
    - With the filter off, `unshare -U` failed with `No space left on device`, which is `--disable-userns` at work.
    - `--disable-userns` writes `/proc/sys/user/max_user_namespaces`, so it cannot be combined with the bound `/proc` fallback (item 6). In that case Fusor relies on the filter alone.
4. **Refuse x32 system calls on x86_64.** x32 shares `AUDIT_ARCH_X86_64` and marks its numbers with bit 30, so a filter that checks only the architecture can be stepped around. The filter now kills any number at or above `0x40000000`.
    - This is **untested on an x86_64 kernel**. A unit test checks it with a BPF evaluator, built for x86_64 and run under emulation. The probe ran only on arm64.
5. **Start bwrap with an empty environment and never pass secrets in its arguments.** In the first version, bwrap inherited the harness environment, and the canary key was readable at `/proc/1/environ` inside the sandbox. Clearing bwrap's environment fixed it.
    - `--setenv` values sit in bwrap's argv, which `/proc/<pid>/cmdline` shows to anyone who can see the process. That includes the sandbox when `/proc` is bound. M1 passes only the proxy address and paths that way, never a secret.
6. **Fall back to a bound `/proc` when a fresh one cannot be mounted.** A container's masked `/proc` refuses a new procfs mount (`Can't mount proc on /newroot/proc`). Binding the outer `/proc` read-only works. It exposes the container's process command lines, but their `environ` files return `Permission denied` across the user namespace.
7. **Narrow the read set; keep a credential deny-list as a backstop.** A deny-list is a fixed set of names checked only at launch, so it misses credentials it does not name and files created later. M1's default read roots should be the subdirectories each toolchain needs, not its whole home:
    - `~/.cargo/registry`, `~/.cargo/git` and `~/.cargo/bin`, not `~/.cargo`;
    - `~/.rustup/toolchains`;
    - the npm, pip and Go module caches, not the directories holding their config.

    Under those roots, M1 also denies these names:
    - `credentials.toml`, `credentials`, `.cargo/credentials.toml` and `.cargo/credentials`;
    - `.npmrc`, `.yarnrc.yml` and `.pypirc`;
    - `.config/gh` and `gh/hosts.yml`;
    - `.netrc`, `.git-credentials`, `.docker/config.json`, `.ssh` and `.gem/credentials`.

    The prototype implements the deny-list for the first three lines only, with whole-root reads. Seatbelt denies each name that exists; a later rule overrides an earlier allow. bubblewrap mounts `/dev/null` over a file and an empty tmpfs over a directory. The probe planted `credentials.toml`, `.npmrc` and `.config/gh/hosts.yml` and could read none.

    An allowlist bounds where data can go, not what data goes. A command that can read a secret can send it to any allowed host, in a package upload or a request to a paste site behind an allowed CDN name.
8. **Close every inherited file descriptor.** Fusor marks every descriptor above 2 close-on-exec at startup.
    - On Linux it uses `close_range(3, ~0U, CLOSE_RANGE_CLOEXEC)`, and walks `/proc/self/fd` on kernels before 5.11.
    - On macOS it walks `/dev/fd`.

    A fixed range is not enough. The round-1 prototype covered fds 3 to 1023. With the descriptor limit raised to 4096 and the outside secret on fd 1500, the sandboxed command read the secret on both platforms. After the fix, fds 7 and 1500 both gave `Bad file descriptor`, with `close_range` and with the forced `/proc/self/fd` fallback.
9. **Allow Unix sockets where the namespaces already isolate them, and reap orphans in the relay.** Neither is in the prototype yet.
    - The prototype's filter blocks `socket(AF_UNIX)`, which breaks test suites that use sockets in the project. Yet the mount and network namespaces already hide host sockets, and abstract sockets are scoped to the network namespace.
    - M1 should allow `AF_UNIX` and keep `AF_VSOCK` blocked, because vsock reaches the host from Docker Desktop's and WSL2's VMs and is not namespaced.
    - On macOS, one rule allowing Unix sockets under the task directory made such a test pass (round 0). The current profile, without that rule, refuses a socket outside the task directory; the two together were not run.
    - With `--as-pid-1` the relay is PID 1 of the sandbox, so orphaned grandchildren reparent to it. It must reap them with a `waitpid(-1, WNOHANG)` loop on `SIGCHLD`, or they stay zombies until the command ends.
10. **Writable caches.** `cargo build --offline` worked with `~/.cargo` and the toolchain read-only. A build that downloads needs a writable cache, either inside the task directory or a per-task cache directory, so M1 needs a setting for it.
11. **Private runtime directory.** The proxy socket lives in a directory made with `mkdtemp` (mode 0700, a fresh name) under `$XDG_RUNTIME_DIR` when it is set, otherwise under the temporary directory.
12. **Bound the proxy.** It dials only global unicast addresses. That is an allow test, so it also refuses:
    - IPv4 `0/8`, `192.0.0/24`, `198.18/15`, multicast and `240/4`;
    - IPv6 `::/96`, NAT64, 6to4, Teredo, `fec0::/10` and `ff00::/8`.

    Unit tests list each block. A client that has not sent a complete request head within 10 s in total is dropped, however slowly it trickles bytes. Connections beyond 64 get a 503.

    A tunnel ends after 300 s with no traffic in either direction. The clock is shared: data in either direction resets it.
    - The first version timed each direction separately. A download with a silent client therefore half-closed the upstream connection after one idle period while data was still arriving.
    - A unit test showed this: the upstream saw EOF after 302 ms with a 300 ms timeout, mid-stream. With the shared clock, it now streams for four idle periods.
    - A second test checks that a fully idle tunnel still closes.
13. **Keep sandboxed commands off the controlling terminal.** `TIOCSTI` on a terminal queues input as if typed. A command that can do it to the user's terminal can run commands in the parent shell after Fusor exits. It was not possible in the prototype on either platform:
    - **macOS:** unsandboxed, `TIOCSTI` on `/dev/tty` and on a terminal stdin is accepted on macOS 27, and the injected `echo INJECTED` appeared. Under the profile, both return `Operation not permitted`. The probe's run had the pty as the command's stdin, so both paths were really tried.
        - The block comes from the profile's `(deny default)`, not from the `/dev/tty` write and ioctl allowances. Adding `(allow file-ioctl)` or `(allow system-privilege)` left it blocked, while `(allow default)` let it through (`macos/tiocsti.py`, `results.txt`).
        - So the protection rests on an operation the spike could not name. M1 should also start the command in a new session (`setsid` before exec), so it has no controlling terminal whatever the profile allows. It should drop the `/dev/tty` write and ioctl allowances unless an interactive mode needs them.
        - The prototype does neither yet.
    - **Linux:** bwrap's `--new-session` already calls `setsid`, which is bubblewrap's fix for CVE-2017-5226.
        - Under `docker run -t`, the command's stdin was the container's pty. Opening `/dev/tty` returned `No such device or address`, and `TIOCSTI` on the inherited stdin returned `Operation not permitted`.
        - The kernel allows legacy `TIOCSTI` (`dev.tty.legacy_tiocsti = 1`), and the same call without the sandbox was accepted (`linux/tiocsti-control.sh`). So the refusal comes from the sandboxed command having no controlling terminal.
    - The probe's `tiocsti-refused` check passes only if `TIOCSTI` was called on at least one terminal and every call failed with `EPERM` or `EIO`. With no terminal it reports SKIP, counted neither way, and the probe lists skipped checks.
        - An earlier version passed with nothing tried: its Linux run had no terminal on stdin, because the runner fed its launcher through stdin. The runner now passes the launcher with `-c`, so the command keeps the caller's stdin.

The proxy covers only proxy-aware HTTPS clients. Plain HTTP gets a 405. `git` over SSH, and tools that ignore `HTTPS_PROXY`, have no network. Seatbelt cannot nest: inside another Seatbelt sandbox, `sandbox-exec` fails with `sandbox_apply: Operation not permitted`. Launch overhead for `/usr/bin/true` (median of 30 runs, round 0) was 9.3 ms on macOS and 3.6 ms on Linux in Docker.

## Where the route departs from the design extracts

- **Off by default leaves sidekick-written trees unconfined.** With the sandbox off, every command a sidekick, gate or the lead runs on a sidekick-authored tree runs with the user's full rights. That includes test scripts, build scripts and hooks the sidekick could have rewritten. Only the policy and the `auto` reviewer stand in front of them. The owner accepted this for functionality. The design should say it plainly: the sandbox is the only boundary against code a model wrote, and it is off unless the user turns it on.
- **Placeholder credentials at the proxy (gap analysis, line 41) are deferred, not ruled out.** A blind CONNECT tunnel carries TLS end to end, so the proxy cannot see or swap a header. Swapping needs the proxy to terminate TLS:
    - a per-run CA whose private key never leaves Fusor's memory;
    - the CA certificate added to the sandbox's trust settings (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, cargo's and git's CA settings);
    - per-host rules that replace a placeholder token with the real one.

    Tools that pin certificates or ignore those variables would fail. Codex's `network-proxy` crate (Apache-2.0) already does this. It terminates CONNECT with a CA held in memory, supports MITM hooks and a read-only "limited" mode, and swaps AWS SigV4 placeholder keys. M1 keeps the blind tunnel. The swap is a v1 item that should start from that crate, under the vendoring rule, if the owner agrees.
- **User-approved local services on per-task ports (gap analysis, line 17) are blocked today.** The route has no path to the host's loopback: on Linux the sandbox has its own network namespace, and on macOS Seatbelt allows only the proxy port. M1 can allow an approved service per task. The user approves the service and Fusor starts it outside the sandbox on a per-task port.
    - On Linux, the relay listens on the same port inside the sandbox and forwards each connection over a second bind-mounted Unix socket. This is the proxy's own mechanism.
    - On macOS, the profile gets one more `network-outbound` rule for `localhost:<port>`.

    Neither is prototyped. A database driver that ignores proxy variables works through this, because it connects to `localhost:<port>` directly.
- **macOS has no die-with-parent (design review, line 107).** Seatbelt does not tie a process to Fusor's lifetime, so a test runner can outlive a crash and keep writing into the task directory. M1 handles this in three steps:
    1. It starts each command as the leader of a new process group, under a small guard process. The guard watches Fusor with `kqueue` `EVFILT_PROC`/`NOTE_EXIT` and kills the group when Fusor exits.
    2. On cancel it signals the group.
    3. On restart, before re-claiming a task, it kills every process whose working directory or open files lie in that task directory. It finds them with `proc_pidinfo`.

    A process that calls `setsid` leaves the group, and step 3 is what catches it. None of this is prototyped. On Linux `--die-with-parent` and the PID namespace cover it.

## Licence of `@anthropic-ai/sandbox-runtime`

**Apache-2.0. Fusor may use or port it, keeping its licence and marking changes. It has no NOTICE file, so a NOTICE entry is Fusor's choice. Fusor does not depend on it.**

| Source | What it says |
|---|---|
| npm metadata, `npm view @anthropic-ai/sandbox-runtime` (version 0.0.82, 2026-11-11) | `"license": "Apache-2.0"`, repository `github.com/anthropics/sandbox-runtime` |
| Published tarball 0.0.82 | `LICENSE` holds the full Apache License 2.0 text (201 lines); there is no `NOTICE` file |
| GitHub repository, `main` at 74f6208 | Licence detected as Apache-2.0 from `LICENSE`; public |

Notes for the owner:

- The package ships compiled JavaScript and prebuilt binaries: static `apply-seccomp` helpers for x64 and arm64 built with `gcc -static`, a Windows helper and a Java proxy agent. Fusor would not redistribute these. Redistributing a statically linked glibc binary raises its own LGPL questions.
- The README calls it a "Beta Research Preview" whose APIs and configuration formats may change.
- I read the npm metadata, the tarball's file list and `LICENSE`, and the repository's README, file tree and the header comments of its seccomp helper sources. I did not read its compiled code.

## Legal decisions

The owner decided both questions on 2026-11-11.

1. **Shipping bubblewrap.** bubblewrap is LGPL-2.0-or-later (`SPDX-License-Identifier: LGPL-2.0-or-later` in `bubblewrap.c`). Fusor is Apache-2.0. Codex vendors bubblewrap's source at `codex-rs/vendor/bubblewrap` (with the LGPL v2 `LICENSE`) and falls back to a bundled `codex-resources/bwrap` when the system has none.
   - **Decided by the owner, 2026-11-11.** Fusor may ship an unmodified upstream bubblewrap build as a separate executable next to the `fusor` binary, under LGPL-2.0-or-later. It ships with bubblewrap's licence text and either a source offer or the matching source. bubblewrap is never linked into Fusor.
   - M1 still requires the system's bubblewrap. Bundling is now an allowed option for later.
2. **Provenance of Codex's Seatbelt policies.** Codex is Apache-2.0. Its policies are `codex-rs/sandboxing/src/seatbelt_base_policy.sbpl`, `seatbelt_network_policy.sbpl` and `seatbelt_read_only_platform_defaults.sbpl` at e58bf8f. The base policy says it is "inspired by Chrome's sandbox policy" and links Chromium's `sandbox/policy/mac/common.sb` and `renderer.sb`. The network policy links Chromium's `network.sb`. Those files are "Copyright The Chromium Authors" under a BSD-3-Clause licence. Codex's `NOTICE` credits only Ratatui. The prototype's profile was written for Fusor from Apple's Seatbelt operations and from what the probe needed. I had read Codex's policies first, so the rules overlap where both need the same operation (`process-fork`, `/dev/null`, `opendirectoryd.libinfo`). No text was copied.
   - **Decided by the owner, 2026-11-11.** Fusor's Seatbelt profile stays independently written.
   - Reading Codex's or Chromium's policies to learn which operations a command needs is allowed.
   - Their text is not copied. If a block is ever copied or adapted, the file gets a header naming Codex (Apache-2.0, with the commit) and Chromium ("Copyright The Chromium Authors", BSD-3-Clause). Both licence texts then go into a third-party notices file.
   - Reason: Codex's policy says it is "inspired by" Chromium's, but it carries no Chromium notice, so which lines are Chromium's own text can't be established.
   - Overlap on single-form functional rules such as `(allow process-fork)` is expected and is not copying.

## Method

### Prototype

`fusor-sbx run --task DIR [--read DIR]... [--cache DIR]... [--allow HOST]... -- CMD` is about 1,200 lines of Rust with one dependency, `libc`. It is outside the Fusor workspace and is kept under the git tag `spike-18-sandbox-prototype`. File names in this record, such as `src/proxy.rs`, `probe.sh` and `macos/tiocsti.py`, are relative to `docs/specs/assets/sandbox-spike/` in that tag; `results.txt` is merged. It has 9 unit tests on Linux and 7 on macOS. One more, for x32, runs only on x86_64.

- **Proxy** (`src/proxy.rs`):
  - CONNECT only. Other methods get 405.
  - It matches an exact host or `*.suffix` subdomains, on port 443, and refuses IP literals.
  - It resolves the name itself and dials only global unicast addresses.
  - It applies the limits in requirement 12.
- **macOS** (`src/macos.rs`): `(deny default)`, plus:
  - process and signal rules for the command's own process tree;
  - `file-read-metadata` everywhere, because path lookups stat every ancestor (contents stay closed);
  - reads of system paths (`/usr`, `/bin`, `/System`, `/private/etc`, `/opt/homebrew` and a few more) and of the task, `--read` and `--cache` directories;
  - denials for credential files in those roots;
  - writes to the task directory and `/dev/null`;
  - three `mach-lookup` services for user lookup and certificate trust;
  - `network-outbound` to the proxy's localhost port only.

  dyld needed `(literal "/")`: without it every command died with SIGABRT.
- **Linux** (`src/linux.rs`): `bwrap --unshare-all --unshare-user --disable-userns --as-pid-1 --die-with-parent --new-session --clearenv`, plus:
  - read-only `/usr`, a few `/etc` files and merged-`/usr` symlinks;
  - a fresh `/proc`, `/dev` and a tmpfs `/tmp`;
  - the task directory read-write, caches and toolchains read-only, with credential files mounted over;
  - the proxy socket and the `fusor-sbx` binary under `/run/fusor`.

  Inside, `fusor-sbx __inner` makes itself non-dumpable and relays 127.0.0.1:3128 to the socket. It then starts the command with `PR_SET_NO_NEW_PRIVS` and the filter.

  The filter is hand-assembled classic BPF with no libseccomp. It kills on a foreign architecture and, on x86_64, on x32 numbers. It returns EPERM for:
  - `ptrace`, `process_vm_readv`, `process_vm_writev`, `pidfd_getfd` and `kcmp`;
  - `unshare`, `setns`, `mount`, `umount2` and `pivot_root`;
  - the keyring calls, `bpf`, `perf_event_open` and `userfaultfd`;
  - `io_uring_*`;
  - `clone` with any namespace flag;
  - `socket(AF_UNIX)` and `socket(AF_VSOCK)`.

  It returns ENOSYS for `clone3`, so libc falls back to `clone`, whose flags the filter can inspect.
- **Environment:** the command gets `HOME` and `TMPDIR` inside the task, plus `PATH`, `TERM`, `LANG` and the proxy variables. Nothing else is inherited, and no descriptor above 2 is.

### Probe

`run-probe.sh` sets up the fixtures and runs `probe.sh` inside the sandbox. A failing check passes only when its output shows the expected error, so a check cannot pass by failing for another reason. An early run caught exactly that: `python3` resolved to a pyenv shim outside the read set, and the "denied" checks passed on `Operation not permitted` from the shim. The runner now puts `/usr/bin` first.

| Check | Expected | macOS error seen | Linux error seen |
|---|---|---|---|
| Read and write the task directory, read the cache | works | | |
| Write the cache | fails | `Operation not permitted` | `Read-only file system` |
| Read, list or write a directory outside | fails | `Operation not permitted` | `No such file or directory` (not mounted) |
| Read planted `credentials.toml`, `.npmrc`, `.config/gh` | no secret | denied | empty |
| Read inherited fds 7 and 1500 | fails | `Bad file descriptor` | same |
| `TIOCSTI` on `/dev/tty` and on a terminal stdin (run under a terminal; SKIP without one) | fails | `Operation not permitted` (both) | `/dev/tty`: open `No such device or address`; stdin: `Operation not permitted` |
| `https://example.com` (allowed) via proxy | 200 | | |
| `https://example.net` (denied) via proxy | fails | `CONNECT tunnel failed, response 403` | same |
| `https://localhost` (allowed name, inward address) via proxy | fails | `response 502` | same |
| Plain HTTP through the proxy | fails | `returned error: 405` | same |
| Allowed host with `--noproxy '*'` | fails | `Could not resolve host` | same |
| Direct IPv4 and IPv6 (`1.1.1.1`, `2606:4700:4700::1111`) | fails | `Couldn't connect to server` | same |
| UDP to `1.1.1.1:53` | fails | `PermissionError: [Errno 1]` | `[Errno 101] Network is unreachable` |
| A listener on the host's loopback | fails | `PermissionError: [Errno 1]` | `ConnectionRefusedError` (own loopback) |
| A Unix socket outside the task directory | fails | `PermissionError: [Errno 1]` | `PermissionError` (seccomp) |
| DNS, `AF_UNIX`, `unshare -U`, `ptrace` | fail | | `rc=2` / `PermissionError` / `Operation not permitted` / `errno 1` |
| Open the relay's `/proc/<pid>/mem` for writing | fails | | `PermissionError: [Errno 13]` |
| Writable memory in any process without seccomp | none | | none |
| `process_vm_readv` into the relay | fails | | `errno 1` |

### Environment and its limits

- **macOS:** macOS 27.0.1 (26A434), Apple silicon. Intel Macs and older macOS releases were not measured. `sandbox-exec` is marked deprecated in its man page but works.
- **Linux:** every Linux row ran in Docker Desktop 29.9.3 on this Mac. That means a LinuxKit 7.0.14 arm64 kernel in a VM, whose only LSMs are `capability,bpf,landlock`. It has no AppArmor, SELinux or Yama. The results show container-runtime policy (seccomp, masked `/proc`) and bubblewrap's behaviour. They do not show an Ubuntu kernel or its AppArmor policy, and no x86_64 kernel was run.
- **Ubuntu packages:** facts were read from Ubuntu 24.04 packages installed in a container: bubblewrap 0.9.0-1ubuntu0.3 and apparmor 4.0.1really4.0.1-0ubuntu0.24.04.9. Also from Ubuntu 25.10's apparmor 5.0.0~alpha1-0ubuntu8.3.
- **AppArmor on Ubuntu 24.04:** it restricts unprivileged user namespaces, and Ubuntu 24.04 ships no profile for `bwrap`. Ubuntu 25.10 ships `/etc/apparmor.d/bwrap-userns-restrict`. That profile grants `userns` to `/usr/bin/bwrap` and moves everything bwrap starts into a `unpriv_bwrap` profile that denies all capabilities.
    - It is narrower than an unconfined `userns` profile for bwrap, which leaves the sandboxed command free to gain capabilities in new namespaces. So the matrix prefers it.
    - It declares `abi <abi/4.0>`, which 24.04's AppArmor 4.0 parses. Loading it on a 24.04 host was not measured.
    - The recommendation comes from Codex's user documentation. It says Codex on Ubuntu 24.04 may still warn that it cannot create a user namespace after bubblewrap is installed, and that the `bwrap-userns-restrict` profile fixes it ([learn.chatgpt.com/docs/sandboxing](https://learn.chatgpt.com/docs/sandboxing), cited in the gap analysis, line 51). I did not find the profile in Codex's source at e58bf8f. Codex's own CI sets `kernel.apparmor_restrict_unprivileged_userns=0` instead (`.github/actions/setup-ci/action.yml`).
- **Rootless Podman** ran nested in a privileged Docker container (Podman 6.1.3, round 0). Podman's default seccomp let bubblewrap create its namespaces. bwrap then failed with `open /proc/11/ns/ns failed`, because the nested container's `/proc` belonged to the outer PID namespace (`NSpid: 104 2`). That is an artifact of nesting, so the Podman row is "not measured".
- **WSL1 and WSL2:** no Windows machine was available.

### Not prototyped

- **Landlock.** It needs no user namespace, so it would work where Ubuntu's AppArmor restriction blocks bubblewrap. Its filesystem rules cannot hide Unix sockets, and Codex dropped it as its default for that reason. ABI 4 (Linux 6.7) adds TCP connect rules and ABI 6 (6.12) adds socket scoping, so it is a candidate fallback for M2.
- **From the section above:** TLS termination, approved local services and the macOS guard process.

### Open items for M1

- Protect `.git/hooks` and `.git/config` inside the task directory as read-only. Otherwise a sandboxed command can plant a hook that later runs unsandboxed. Codex does this for `.git`.
- Add a startup check that runs `bwrap ... true` once and reports the matrix row and fix.
- Add the Linux relay as an argv-0 or hidden-subcommand mode of the `fusor` binary (orphan reaping is requirement 9).
- Make the toolchain read set configurable, with defaults for Rust, Node, Python and Go and the credential denials above.
- Run x86_64 Linux and an Ubuntu 24.04 host in CI, the x32 refusal included. The `ubuntu-24.04` runner hits the AppArmor restriction, per a [public report](https://github.com/cgfixit/CG-agent-harness/issues/150).

## Sources

- [anthropics/sandbox-runtime](https://github.com/anthropics/sandbox-runtime), and npm `@anthropic-ai/sandbox-runtime` 0.0.82
- [openai/codex](https://github.com/openai/codex) at e58bf8f:
  - `codex-rs/sandboxing/src/*.sbpl`, `codex-rs/linux-sandbox/README.md`, `codex-rs/linux-sandbox/src/seccomp.rs`, `codex-rs/bwrap/build.rs`, `NOTICE`;
  - `codex-rs/network-proxy/README.md`, `.github/actions/setup-ci/action.yml`.
- [containers/bubblewrap](https://github.com/containers/bubblewrap) v0.9.0. The v0.8.0 release notes add `--disable-userns`.
- [moby/profiles](https://github.com/moby/profiles) `seccomp/default.json` at 6049e40
- Podman's `/usr/share/containers/seccomp.json` in `quay.io/podman/stable` (Podman 6.1.3)
- Ubuntu 24.04 `apparmor` package (`/usr/lib/sysctl.d/10-apparmor.conf`, `/etc/apparmor.d/`), and Ubuntu 25.10 `apparmor` package (`/etc/apparmor.d/bwrap-userns-restrict`)
- [Chromium `sandbox/policy/mac/common.sb`](https://source.chromium.org/chromium/chromium/src/+/main:sandbox/policy/mac/common.sb)
- [AppArmor wiki: unprivileged user namespace restriction](https://gitlab.com/apparmor/apparmor/-/wikis/unprivileged_userns_restriction)
