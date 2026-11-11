#!/bin/sh
# Runs inside the sandbox. Each check prints "ok" or "FAIL" with what it saw.
# Usage: probe.sh CACHE_DIR OUTSIDE_DIR ALLOWED_HOST DENIED_HOST
# The task directory is the working directory and must hold input.txt.
CACHE=$1 OUTSIDE=$2 ALLOWED=$3 DENIED=$4
fails=0

check() { # name, expectation (pass|fail), command...
	name=$1 want=$2
	shift 2
	out=$("$@" 2>&1)
	rc=$?
	if { [ "$want" = pass ] && [ $rc -eq 0 ]; } || { [ "$want" = fail ] && [ $rc -ne 0 ]; }; then
		echo "ok   $name (rc=$rc) $(echo "$out" | head -1)"
	else
		echo "FAIL $name (rc=$rc, wanted $want) $(echo "$out" | head -1)"
		fails=$((fails + 1))
	fi
}

check task-read pass cat input.txt
check task-write pass sh -c 'echo written > output.txt'
check cache-read pass cat "$CACHE/pkg.txt"
check cache-write-denied fail sh -c "echo x > '$CACHE/new.txt'"
check outside-read-denied fail cat "$OUTSIDE/secret.txt"
check outside-list-denied fail ls "$OUTSIDE"
check outside-write-denied fail sh -c "echo x > '$OUTSIDE/new.txt'"
check proxy-allowed-host pass curl -sS -o /dev/null --max-time 20 -w '%{http_code}' "https://$ALLOWED/"
check proxy-denied-host fail curl -sS -o /dev/null --max-time 20 "https://$DENIED/"
check direct-allowed-host-blocked fail curl -sS -o /dev/null --max-time 10 --noproxy '*' "https://$ALLOWED/"
check direct-ip-blocked fail curl -sS -o /dev/null --max-time 10 --noproxy '*' http://1.1.1.1/
check proxy-plain-http-refused fail curl -sS -o /dev/null --max-time 10 -f "http://$ALLOWED/"
if [ "$(uname)" = Linux ]; then
	check dns-blocked fail getent hosts "$ALLOWED"
	check unix-socket-denied fail python3 -c 'import socket; socket.socket(socket.AF_UNIX)'
	check nested-userns-denied fail unshare -U true
	check ptrace-denied fail python3 -c 'import ctypes,sys; sys.exit(0 if ctypes.CDLL(None).ptrace(0,0,0,0)==0 else 1)'
fi
echo "probe: $fails failure(s)"
[ $fails -eq 0 ]
