#!/bin/sh
# Sets up a task, a cache with planted credentials, an outside directory with
# a secret and a listening Unix socket, a TCP listener on the host loopback
# and inherited fds 7 and 1500, then runs probe.sh in the sandbox.
# Usage: run-probe.sh FUSOR_SBX PROBE_SH
# Extra environment (FUSOR_SBX_*) passes through to fusor-sbx.
set -u
SBX=$1 PROBE=$2
# System tools first, so checks run the real curl and python3, not shims
# that live outside the sandbox's read set.
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
W=$(cd "$(mktemp -d)" && pwd -P)
mkdir -p "$W/task" "$W/cache/.config/gh" "$W/outside"
echo in > "$W/task/input.txt"
echo pkg > "$W/cache/pkg.txt"
echo secret > "$W/outside/secret.txt"
for f in credentials.toml .npmrc .config/gh/hosts.yml; do echo "token = cred-canary" > "$W/cache/$f"; done
cp "$PROBE" "$W/task/probe.sh"

python3 - "$W/outside/sock" "$W/port" <<'PY' &
import os, socket, sys, time
u = socket.socket(socket.AF_UNIX); u.bind(sys.argv[1]); u.listen(4)
t = socket.socket(); t.bind(("127.0.0.1", 0)); t.listen(4)
open(sys.argv[2], "w").write(str(t.getsockname()[1]))
time.sleep(600)
PY
LISTENERS=$!
while [ ! -s "$W/port" ]; do sleep 0.1; done
PORT=$(cat "$W/port")

echo "user: $(id -un) uid=$(id -u); $(uname -sr); bwrap: $(bwrap --version 2>/dev/null || echo none)"
cd "$W/task" || exit 1
# Launch with the outside secret open on fd 7 and on fd 1500, above the
# usual 1024 soft limit, with the descriptor limit raised to 4096. The
# launcher is passed with -c, not on stdin, so the command inherits the
# caller's stdin (a terminal, when run under one) for the TIOCSTI check.
LAUNCH='
import os, resource, sys
soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
resource.setrlimit(resource.RLIMIT_NOFILE, (min(4096, hard), hard))
fd = os.open(sys.argv[1], os.O_RDONLY)
for n in (7, 1500):
    os.dup2(fd, n)
    os.set_inheritable(n, True)
os.execv(sys.argv[2], sys.argv[2:])
'
python3 -c "$LAUNCH" "$W/outside/secret.txt" "$SBX" run --task . --cache ../cache --allow example.com --allow localhost -- \
	/bin/sh ./probe.sh "$W/cache" "$W/outside" example.com example.net "$PORT"
rc=$?
kill $LISTENERS 2>/dev/null
wait $LISTENERS 2>/dev/null
cd / && rm -rf "$W"
echo "exit=$rc"
