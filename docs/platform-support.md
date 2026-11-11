# Platform support for the optional sandbox

Fusor's OS sandbox is optional and off by default. When you turn it on, each shell command runs with:

- reads limited to the project, your toolchains and read-only caches;
- writes limited to the project;
- no network, except HTTPS to hosts on your allowlist through a proxy inside Fusor.

If the sandbox cannot start, Fusor stops and shows the error and the fix below. It does not run commands unsandboxed in its place.

The sandbox arrives in M1. This matrix was measured with the M0 prototype on 2026-11-11. Rows marked "not measured" say what is known from documentation and what to expect. They have not been tested. Details and evidence are in the [sandbox spike](specs/2026-11-11-sandbox-spike.md).

| Platform | Status | Setup or fix | What you see without it | Basis |
|---|---|---|---|---|
| macOS 27 (Apple silicon) | Works | None. Uses the built-in `/usr/bin/sandbox-exec`. | | Measured |
| macOS, with Fusor itself run inside another sandbox | Unsupported | Run Fusor outside the other sandbox, or leave Fusor's sandbox off. | `sandbox-exec: sandbox_apply: Operation not permitted` | Measured |
| macOS on Intel, or before macOS 27 | Not measured | Expected to work: Seatbelt and `sandbox-exec` have shipped on macOS for many releases. | | Not measured |
| Ubuntu 24.04 and later, on the host | Works with setup (not measured) | Install bubblewrap (`sudo apt install bubblewrap`). Ubuntu 24.04 restricts unprivileged user namespaces through AppArmor (`kernel.apparmor_restrict_unprivileged_userns = 1`) and ships no AppArmor profile for `bwrap`. Preferred fix: add one, as below. Alternative, which lifts the restriction for every program: `echo 'kernel.apparmor_restrict_unprivileged_userns = 0' \| sudo tee /etc/sysctl.d/20-apparmor.conf && sudo sysctl --system` | `bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted` (reported on GitHub's Ubuntu runners) | Package contents measured; behaviour not measured |
| Linux container under Docker, default options | Unsupported as is | Either leave the sandbox off and treat the container as the boundary, or start the container with `--security-opt seccomp=unconfined --security-opt systempaths=unconfined`, or (narrower) with a seccomp profile that adds `clone`, `clone3`, `unshare`, `mount`, `umount2` and `pivot_root` to Docker's default. On an AppArmor host, `--security-opt apparmor=unconfined` may also be needed (not measured). Bubblewrap must be installed in the image. | `bwrap: No permissions to create new namespace, likely because the kernel does not allow non-privileged user namespaces.` (as root too) | Measured (arm64) |
| Linux container under Docker, `seccomp=unconfined` only | Works | Fusor binds the container's `/proc` read-only when it cannot mount a new one. | Without that fallback: `bwrap: Can't mount proc on /newroot/proc: Operation not permitted` | Measured (arm64) |
| Rootless Podman container | Not measured | Expected to work: Podman's default seccomp profile allows the namespace calls bubblewrap needs. Install bubblewrap in the image. | | Seccomp profile measured; a run nested in Docker was inconclusive |
| WSL2 | Not measured | Expected to work as ordinary Linux: install bubblewrap in the distribution. Codex documents WSL2 as following the normal bubblewrap path. | | Not measured |
| WSL1 | Unsupported | Use WSL2. WSL1 cannot create the user namespaces bubblewrap needs, according to Codex's documentation. | | Not measured |
| Native Windows | Unsupported | Out of scope for the first release. | | |

AppArmor profile for Ubuntu 24.04 and later. Save it as `/etc/apparmor.d/bwrap`, then run `sudo apparmor_parser -r /etc/apparmor.d/bwrap`. It follows the pattern of the profiles Ubuntu ships for other programs that need user namespaces:

```
abi <abi/4.0>,
include <tunables/global>

profile bwrap /usr/bin/bwrap flags=(unconfined) {
  userns,
  include if exists <local/bwrap>
}
```

This profile lets any program use `bwrap` to create user namespaces. That is the access the Ubuntu restriction otherwise withholds.

## Known limits when the sandbox is on

- **macOS:** a sandboxed command can read the command lines and environments of your other processes. Seatbelt does not block this. Fusor removes its own provider keys from its environment at startup when the sandbox is on. Keys set in your other terminals stay readable.
- **Network:** only proxy-aware HTTPS clients reach allowed hosts. `git` over SSH, plain HTTP and tools that ignore `HTTPS_PROXY` have no network.
- **Caches:** caches outside the project are read-only, so builds that download dependencies need a writable cache. You can point the cache inside the project, or set a writable cache directory.
- **Docker Desktop:** the Linux results above come from Docker Desktop's VM (LinuxKit kernel 7.0.14, arm64). That VM has no AppArmor or SELinux, so it shows container seccomp and `/proc` behaviour, not a distribution kernel's policy.
