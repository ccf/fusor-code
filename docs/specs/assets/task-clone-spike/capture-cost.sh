#!/usr/bin/env bash
# Cost of capturing a task's worktree into the harness repo. The first two variants give git
# the worktree (rule 2 as of fix round 2: a fresh or a persistent index); the last uses the
# Fusor-side walk in capture.py, which never gives git the worktree (rule 2 since round 3).
# Usage: capture-cost.sh WORKDIR [NFILES]   (WORKDIR must not exist; default 30000 files)
set -euo pipefail
W=${1:?WORKDIR} N=${2:-30000}
[ -e "$W" ] && { echo "refusing: $W exists" >&2; exit 2; }
mkdir -p "$W" && W=$(cd "$W" && pwd -P)
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=spike GIT_AUTHOR_EMAIL=spike@example.invalid
export GIT_COMMITTER_NAME=spike GIT_COMMITTER_EMAIL=spike@example.invalid
hgit() { git -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }
now() { python3 -c 'import time; print(time.time())'; }
dt() { python3 -c "print(round($2 - $1, 3))"; }

# A user repo with N files of 4 KB each, a harness repo copied from it, a task built by hand.
git init -q -b main "$W/u"
python3 -I - "$W/u" "$N" <<'PY'
import os, sys
root, n = sys.argv[1], int(sys.argv[2])
for i in range(n):
    d = os.path.join(root, f"d{i // 500:03d}")
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, f"f{i}.txt"), "w") as f:
        f.write((f"{i} " * 1024)[:4096])
PY
git -C "$W/u" add -A && git -C "$W/u" commit -qm base
hgit clone -q --bare --local --no-hardlinks "$W/u" "$W/h.git"
base=$(git -C "$W/h.git" rev-parse main)
git init -q --template= "$W/t"
echo "$W/h.git/objects" > "$W/t/.git/objects/info/alternates"
hgit -C "$W/t" update-ref refs/heads/task "$base"
hgit -C "$W/t" symbolic-ref HEAD refs/heads/task
hgit -C "$W/t" checkout -q -f task
echo edit >> "$W/t/d000/f0.txt"           # the agent's change

capture() {  # capture INDEX [fresh]
    [ "${2:-}" = fresh ] && rm -f "$1"
    [ -f "$1" ] || GIT_INDEX_FILE=$1 hgit --git-dir="$W/h.git" --work-tree="$W/t" read-tree "$base"
    GIT_INDEX_FILE=$1 hgit --git-dir="$W/h.git" --work-tree="$W/t" add -A
    GIT_INDEX_FILE=$1 hgit --git-dir="$W/h.git" write-tree > /dev/null
}
echo "files: $N"
for i in 1 2 3; do s=$(now); capture "$W/fresh.idx" fresh; echo "fresh index, capture $i: $(dt "$s" "$(now)") s"; done
for i in 1 2 3; do s=$(now); capture "$W/persist.idx"; echo "persistent index, capture $i: $(dt "$s" "$(now)") s"; done
D=$(cd "$(dirname "$0")" && pwd -P)
walk() {  # the Fusor-side capture (rule 2 since fix round 3)
    python3 -I "$D/capture.py" --harness-repo "$W/h.git" --task "$W/t" --base "$base" \
        --ref refs/fusor/capture/t "$@" > /dev/null
}
s=$(now); walk; echo "Fusor-side walk, no stat cache: $(dt "$s" "$(now)") s"
for i in 1 2 3; do s=$(now); walk --cache "$W/h.git/fusor-cache.json"; echo "Fusor-side walk, stat cache, capture $i: $(dt "$s" "$(now)") s"; done
rm -rf "$W"
