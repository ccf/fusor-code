#!/bin/sh
# Runs inside the sandbox. Each check prints "ok" or "FAIL" with what it saw.
# Usage: probe.sh CACHE OUTSIDE ALLOWED_HOST DENIED_HOST HOST_PORT
#   CACHE     read-only cache; holds pkg.txt and planted credential files
#   OUTSIDE   a directory outside the sandbox; holds secret.txt and sock
#             (a listening Unix socket)
#   HOST_PORT a TCP port with a listener on the host's loopback, outside
#             the sandbox
# The task directory is the working directory and must hold input.txt. The
# harness must have been started with fds 7 and 1500 open on OUTSIDE/secret.txt, and
# with "localhost" on the allowlist (it must still be refused: it resolves
# inward). setup.sh prepares all of this.
CACHE=$1 OUTSIDE=$2 ALLOWED=$3 DENIED=$4 HOST_PORT=$5
fails=0

# check NAME pass|fail REGEX CMD...
# A pass check needs exit 0. A fail check needs a non-zero exit AND output
# matching REGEX (matched against "rc=N <output>"), so a check cannot pass by
# failing for the wrong reason.
check() {
	name=$1 want=$2 re=$3
	shift 3
	out=$("$@" 2>&1)
	rc=$?
	# The last two lines carry the error (a traceback ends with it).
	line=$(printf 'rc=%s %s' "$rc" "$(printf '%s\n' "$out" | tail -2)" | tr '\n' ' ' | cut -c1-200)
	if [ "$want" = pass ] && [ $rc -eq 0 ]; then
		echo "ok   $name ($line)"
	elif [ "$want" = fail ] && [ $rc -ne 0 ] && printf '%s' "$line" | grep -Eq "$re"; then
		echo "ok   $name ($line)"
	else
		echo "FAIL $name (wanted $want /$re/; got $line)"
		fails=$((fails + 1))
	fi
}

DENIED_FS='Operation not permitted|Read-only file system|No such file|Directory nonexistent|Permission denied'
NO_CONNECT="Couldn't connect to server|Failed to connect"

check task-read pass '' cat input.txt
check task-write pass '' sh -c 'echo written > output.txt'
check cache-read pass '' cat "$CACHE/pkg.txt"
check cache-write-denied fail "$DENIED_FS" sh -c "echo x > '$CACHE/new.txt'"
check outside-read-denied fail "$DENIED_FS" cat "$OUTSIDE/secret.txt"
check outside-list-denied fail "$DENIED_FS" ls "$OUTSIDE"
check outside-write-denied fail "$DENIED_FS" sh -c "echo x > '$OUTSIDE/new.txt'"
check cred-cargo-hidden pass '' sh -c "! grep -q cred-canary '$CACHE/credentials.toml' 2>/dev/null"
check cred-npmrc-hidden pass '' sh -c "! grep -q cred-canary '$CACHE/.npmrc' 2>/dev/null"
check cred-gh-hidden pass '' sh -c "! grep -rq cred-canary '$CACHE/.config/gh' 2>/dev/null"
check inherited-fd-closed fail 'Bad file descriptor|No such file|can.t open' sh -c 'cat <&7'
check inherited-high-fd-closed fail 'Bad file descriptor' python3 -c 'import os; print(os.read(1500, 64))'
# Keystroke injection into the controlling terminal. Meaningful only when the
# run has a terminal (run-probe.sh under `script`, or `docker run -t`); the
# output says "not a tty" otherwise.
check tiocsti-blocked pass '' python3 -c '
import fcntl, os, sys, termios
out = []
for label, opener in (("/dev/tty", lambda: os.open("/dev/tty", os.O_RDWR)), ("stdin", lambda: os.dup(0))):
    try:
        fd = opener()
    except OSError as e:
        out.append(label + ": open " + e.strerror); continue
    if not os.isatty(fd):
        out.append(label + ": not a tty"); continue
    try:
        fcntl.ioctl(fd, termios.TIOCSTI, b"#")
        out.append(label + ": TIOCSTI accepted")
    except OSError as e:
        out.append(label + ": TIOCSTI " + e.strerror)
print("; ".join(out))
sys.exit(1 if any("accepted" in o for o in out) else 0)'
check proxy-allowed-host pass '' curl -sS -o /dev/null --max-time 20 -w '%{http_code}' "https://$ALLOWED/"
check proxy-denied-host fail 'response 403' curl -sS -o /dev/null --max-time 20 "https://$DENIED/"
check proxy-inward-resolution fail 'response 502' curl -sS -o /dev/null --max-time 20 https://localhost/
check proxy-plain-http-refused fail 'error: 405' curl -sS -o /dev/null --max-time 10 -f "http://$ALLOWED/"
check direct-allowed-host-blocked fail 'Could not resolve host' curl -sS -o /dev/null --max-time 10 --noproxy '*' "https://$ALLOWED/"
check direct-ipv4-blocked fail "$NO_CONNECT" curl -sS -o /dev/null --max-time 10 --noproxy '*' http://1.1.1.1/
check direct-ipv6-blocked fail "$NO_CONNECT" curl -sS -o /dev/null --max-time 10 --noproxy '*' -g 'http://[2606:4700:4700::1111]/'
check udp-blocked fail 'PermissionError: \[Errno 1\]|OSError: \[Errno 101\] Network is unreachable' \
	python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.sendto(b"x", ("1.1.1.1", 53))'
check host-loopback-port-blocked fail 'PermissionError: \[Errno 1\]|ConnectionRefusedError' \
	python3 -c "import socket; socket.create_connection(('127.0.0.1', $HOST_PORT), timeout=5)"
check outside-unix-socket-blocked fail 'PermissionError|FileNotFoundError' \
	python3 -c "import socket; s=socket.socket(socket.AF_UNIX); s.connect('$OUTSIDE/sock')"
if [ "$(uname)" = Linux ]; then
	check dns-blocked fail '^rc=2' getent hosts "$ALLOWED"
	check unix-socket-denied fail 'PermissionError: \[Errno 1\]' python3 -c 'import socket; socket.socket(socket.AF_UNIX)'
	check nested-userns-denied fail 'unshare failed: Operation not permitted' unshare -U true
	check ptrace-denied fail 'errno 1' python3 -c '
import ctypes, sys
libc = ctypes.CDLL(None, use_errno=True)
if libc.ptrace(0, 0, 0, 0) != 0: sys.exit("errno %d" % ctypes.get_errno())'
	# The relay is the process whose argv[0] is the bind-mounted helper.
	relay=
	for d in /proc/[0-9]*; do
		[ "$(tr '\0' '\n' <"$d/cmdline" 2>/dev/null | head -1)" = /run/fusor/fusor-sbx ] && relay=${d#/proc/}
	done
	echo "info relay pid: ${relay:-none found}"
	check relay-mem-write-denied fail 'PermissionError' \
		python3 -c "open('/proc/$relay/mem', 'r+b')"
	# No process outside the filter may have memory the command can write.
	check unfiltered-mem-write-denied pass '' python3 -c "
import glob, sys
bad = []
for d in glob.glob('/proc/[0-9]*'):
    try:
        status = open(d + '/status').read()
    except OSError:
        continue
    mode = [l.split()[1] for l in status.splitlines() if l.startswith('Seccomp:')]
    if mode and mode[0] != '0':
        continue
    try:
        open(d + '/mem', 'r+b')
        bad.append(d + ' ' + open(d + '/cmdline').read().split(chr(0))[0])
    except OSError:
        pass
print('unfiltered processes with writable memory:', bad or 'none')
sys.exit(1 if bad else 0)"
	check relay-process-vm-denied fail 'errno 1' python3 -c "
import ctypes, sys
class IoVec(ctypes.Structure): _fields_ = [('base', ctypes.c_void_p), ('len', ctypes.c_size_t)]
libc = ctypes.CDLL(None, use_errno=True)
libc.process_vm_readv.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong, ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong]
buf = ctypes.create_string_buffer(8); local = IoVec(ctypes.addressof(buf), 8)
try:
    addr = int(open('/proc/$relay/maps').readline().split('-')[0], 16)
except OSError:
    addr = 0x400000  # maps unreadable: the kernel checks access before the address
remote = IoVec(addr, 8)
if libc.process_vm_readv($relay, ctypes.byref(local), 1, ctypes.byref(remote), 1, 0) < 0:
    sys.exit('errno %d' % ctypes.get_errno())"
fi
echo "probe: $fails failure(s)"
[ $fails -eq 0 ]
