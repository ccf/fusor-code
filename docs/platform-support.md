# Planned sandbox: platform notes

Fusor 0.2 has no sandbox; this page records measurements for a planned sandbox. Setting `sandbox.enabled` to `true` makes Fusor refuse to start, with exit code 4.

The planned sandbox is optional and off by default. When it is turned on, each shell command runs with:

- reads limited to the project, your toolchains and read-only caches;
- writes limited to the project;
- no network, except HTTPS to hosts on your allowlist through a proxy inside Fusor.

If the sandbox cannot start, Fusor stops and shows the error and the fix below. It does not run commands unsandboxed in its place.

This matrix was measured with a prototype on 2026-11-11. Rows marked "not measured" say what is known from documentation and what to expect. They have not been tested. Details and evidence are in the [sandbox spike](specs/2026-11-11-sandbox-spike.md).

| Platform | Status | Setup or fix | What you see without it | Basis |
|---|---|---|---|---|
| macOS 27 (Apple silicon) | Works | None. Uses the built-in `/usr/bin/sandbox-exec`. | | Measured |
| macOS, with Fusor itself run inside another sandbox | Unsupported | Run Fusor outside the other sandbox, or leave Fusor's sandbox off. | `sandbox-exec: sandbox_apply: Operation not permitted` | Measured |
| macOS on Intel (Fusor 0.1.0, or built from source), or before macOS 27 | Not measured | Expected to work: Seatbelt and `sandbox-exec` have shipped on macOS for many releases. | | Not measured |
| Ubuntu 24.04, on the host | Works with setup (not measured) | Install bubblewrap (`sudo apt install bubblewrap`). Ubuntu 24.04 restricts unprivileged user namespaces through AppArmor (`kernel.apparmor_restrict_unprivileged_userns = 1`) and ships no AppArmor profile for `bwrap`. Add one, as below. | `bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted` (reported on GitHub's Ubuntu runners) | Package contents measured; behaviour not measured |
| Linux container under Docker, default options | Unsupported as is | Either leave the sandbox off and treat the container as the boundary, or start the container with `--security-opt seccomp=unconfined --security-opt systempaths=unconfined`, or (narrower) with a seccomp profile that adds `clone`, `clone3`, `unshare`, `mount`, `umount2` and `pivot_root` to Docker's default. On an AppArmor host, `--security-opt apparmor=unconfined` may also be needed (not measured). Bubblewrap must be installed in the image. | `bwrap: No permissions to create new namespace, likely because the kernel does not allow non-privileged user namespaces.` (as root too) | Measured (arm64) |
| Linux container under Docker, `seccomp=unconfined` only | Works, with Fusor's `/proc` fallback | Fusor binds the container's `/proc` read-only when it cannot mount a new one. The run used the prototype's `FUSOR_SBX_PROC=bind` switch, which the planned sandbox makes automatic. Nested user namespaces are then blocked by seccomp alone, because `--disable-userns` needs a fresh `/proc`. | Without the fallback: `bwrap: Can't mount proc on /newroot/proc: Operation not permitted` | Measured (arm64) |
| Rootless Podman container | Not measured | Expected to work: Podman's default seccomp profile allows the namespace calls bubblewrap needs. Install bubblewrap in the image. | | Seccomp profile measured; a run nested in Docker was inconclusive |
| WSL2 | Not measured | Expected to work as ordinary Linux: install bubblewrap in the distribution. Codex documents WSL2 as following the normal bubblewrap path. | | Not measured |
| WSL1 | Not measured | Expected not to work: WSL1 has no Linux kernel, so it cannot create the user namespaces bubblewrap needs. Codex's documentation says the same and rejects WSL1. Use WSL2. | | Not measured: no Windows machine |
| Native Windows | Unsupported | Out of scope for the first release. | | Owner decision, 2026-11-06: macOS and Linux first |

### AppArmor setup for Ubuntu 24.04

Pick one of these. None was tested on an Ubuntu 24.04 host.

1. **Preferred: Ubuntu's own `bwrap-userns-restrict` profile,** which Codex's documentation also recommends. Ubuntu 25.10 ships it in its `apparmor` package (5.0.0~alpha1-0ubuntu8.3) as `/etc/apparmor.d/bwrap-userns-restrict`. Copy that file to the same path on 24.04, then run `sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict`. It declares `abi <abi/4.0>`, which 24.04's AppArmor 4.0 parses. It lets `/usr/bin/bwrap` create user namespaces. Everything bwrap starts runs under a profile that denies all capabilities, so the sandboxed command cannot gain privileges in a namespace of its own.
2. **A minimal profile.** Save this as `/etc/apparmor.d/bwrap`, then run `sudo apparmor_parser -r /etc/apparmor.d/bwrap`:

   ```
   abi <abi/4.0>,
   include <tunables/global>

   profile bwrap /usr/bin/bwrap flags=(unconfined) {
     userns,
     include if exists <local/bwrap>
   }
   ```

   It follows the pattern Ubuntu uses for other programs that need user namespaces. It is broader than option 1: processes that bwrap starts are not stripped of capabilities by AppArmor. Fusor's seccomp filter and `--disable-userns` still block nested namespaces.
3. **Lift the restriction for every program:** `echo 'kernel.apparmor_restrict_unprivileged_userns = 0' | sudo tee /etc/sysctl.d/20-apparmor.conf && sudo sysctl --system`. This is what Codex's CI does. It weakens the system's defences, not just bwrap's.

## Known limits when the sandbox is on

- **macOS keys in environment variables:** a sandboxed command can read the command line and environment that any of your non-Apple processes started with. Seatbelt does not block this. The plan is that, when the sandbox is on, Fusor re-executes itself in place at startup without its provider keys, so Fusor's own process does not show them. But if you `export` a key in a shell, every program you then start from that shell carries it and exposes it: `python3` from pyenv, `node` or `cargo`. Keep provider keys in Fusor's credential file, not in an exported variable.
- **Network:** only proxy-aware HTTPS clients reach allowed hosts. `git` over SSH, plain HTTP and tools that ignore `HTTPS_PROXY` have no network. The allowlist limits where data can go, not what goes there: a command that can read a secret can send it to any allowed host.
- **Credentials:** sandboxed commands read only the parts of your toolchain directories that builds need, such as `~/.cargo/registry` rather than all of `~/.cargo`. Known credential files under those directories are hidden as well: cargo, npm, Yarn, PyPI, RubyGems, Docker and GitHub CLI credentials, `.netrc`, `.git-credentials` and `.ssh`. Commands that publish packages or call `gh` need to run with the sandbox off.
- **Caches:** caches outside the project are read-only, so builds that download dependencies need a writable cache. You can point the cache inside the project, or set a writable cache directory.
- **Docker Desktop:** the Linux results above come from Docker Desktop's VM (LinuxKit kernel 7.0.14, arm64). That VM has no AppArmor or SELinux, so it shows container seccomp and `/proc` behaviour, not a distribution kernel's policy.
