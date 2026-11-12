#!/usr/bin/env bash
# Time harness-repo creation by copy and by hardlink, one run each (n=1).
# Reconstructs, after the fact, the shell loop that produced results/mac-bare-modes.jsonl.
# That loop ran plain git; this script runs git the way the harness does. Usage: bare-modes.sh USERDIR WORKDIR
# USERDIR holds the stand-in user repos (cargo, axios, fusor, linux); WORKDIR is scratch
# on the same filesystem.
set -euo pipefail
U=${1:?USERDIR} W=${2:?WORKDIR}
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
now() { python3 -c 'import time; print(time.time())'; }
for r in cargo axios fusor linux; do
    for m in copy hardlink; do
        rm -rf "$W/bt.git"
        f=""
        [ "$m" = copy ] && f=--no-hardlinks
        s=$(now)
        git -c core.hooksPath=/dev/null -c core.fsmonitor=false clone -q --bare --local $f "$U/$r" "$W/bt.git"
        e=$(now)
        printf '{"kind":"bare","repo":"%s","mode":"%s","seconds":%s}\n' "$r" "$m" \
            "$(python3 -c "print(round($e - $s, 3))")"
    done
done
rm -rf "$W/bt.git"
