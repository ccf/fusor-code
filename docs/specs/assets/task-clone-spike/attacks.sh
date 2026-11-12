#!/usr/bin/env bash
# Task-clone spike: re-run the ADR-002 attacks against scratch repos only.
#
# Usage: attacks.sh WORKDIR   (WORKDIR must not exist; everything is created under it)
#
# Each case builds a stand-in "user" repo, lets an "agent" act inside its task checkout,
# then lets the "user" act in their own repo, and reports what reached the user.
# Markers in WORKDIR/markers show which planted commands ran.
set -u

W=${1:?usage: attacks.sh WORKDIR}
[ -e "$W" ] && { echo "refusing: $W exists" >&2; exit 2; }
mkdir -p "$W/markers"
W=$(cd "$W" && pwd -P)
M=$W/markers

# Neither the user's nor the harness's real git config takes part.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=spike GIT_AUTHOR_EMAIL=spike@example.invalid
export GIT_COMMITTER_NAME=spike GIT_COMMITTER_EMAIL=spike@example.invalid

# The harness's own git: hooks off, fsmonitor off.
hgit() { git -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }

say() { printf '%s\n' "$*"; }
markers() { ls "$M" | tr '\n' ' '; }

# A stand-in user repo: two commits and one stash entry.
make_user() {
    git init -q -b main "$1"
    echo one > "$1/file" && git -C "$1" add file && git -C "$1" commit -qm one
    echo two >> "$1/file" && git -C "$1" commit -qam two
    echo wip >> "$1/file" && git -C "$1" stash -q
}

# What the user would care about: config, hooks, refs, stash and object health.
fingerprint() {
    {
        cat "$1/.git/config"
        ls -la "$1/.git/hooks" | awk '{print $1, $NF}'
        git -C "$1" for-each-ref
        git -C "$1" stash list
        git -C "$1" fsck --full --no-progress 2>&1
    } | shasum | cut -c1-12
}

# The three ADR-002 attacks, run by the agent in its checkout $1.
agent_attacks() {
    local co=$1 common
    echo agent > "$co/agent.txt" && git -C "$co" add agent.txt && git -C "$co" commit -qm agent
    common=$(git -C "$co" rev-parse --path-format=absolute --git-common-dir)
    printf '#!/bin/sh\ntouch %s/post-merge-ran\n' "$M" > "$common/hooks/post-merge"
    chmod +x "$common/hooks/post-merge"
    git -C "$co" config core.fsmonitor "touch $M/fsmonitor-ran; false"
    git -C "$co" stash clear
}

# The user then works in their own repo as usual.
user_acts() {
    local u=$1 ref=$2
    git -C "$u" status --porcelain > /dev/null
    git -C "$u" merge -q --no-edit "$ref" > /dev/null 2>&1
}

say "git: $(git --version)"
say

say "== Control: linked worktree (what ADR-002 rules out) =="
make_user "$W/u1"
git -C "$W/u1" worktree add -q "$W/wt1" -b task
before=$(fingerprint "$W/u1")
agent_attacks "$W/wt1"
after_agent=$(fingerprint "$W/u1")
user_acts "$W/u1" task
say "user repo fingerprint before=$before after-agent=$after_agent"
say "stash entries left in user repo: $(git -C "$W/u1" stash list | wc -l | tr -d ' ')"
say "markers: $(markers)"
rm -f "$M"/*
say

say "== Per-task clone: harness bare repo fed with --no-local, task clone --shared, no remote =="
make_user "$W/u2"
hgit clone -q --bare --no-local "$W/u2" "$W/repos/u2.git"
hgit clone -q --shared "$W/repos/u2.git" "$W/t2"
hgit -C "$W/t2" remote remove origin
before=$(fingerprint "$W/u2")
bare_before=$(cat "$W/repos/u2.git/config"; ls "$W/repos/u2.git/hooks"; git -C "$W/repos/u2.git" for-each-ref)
bare_before=$(printf '%s' "$bare_before" | shasum | cut -c1-12)
agent_attacks "$W/t2"
# Extra config an agent might plant to catch the harness when it collects the result.
git -C "$W/t2" config uploadpack.packObjectsHook "touch $M/packobjectshook-ran;"
git -C "$W/t2" config core.alternateRefsCommand "touch $M/alternaterefs-ran; true"
printf '#!/bin/sh\ntouch %s/t2-hook-ran\n' "$M" > "$W/t2/.git/hooks/pre-push"
chmod +x "$W/t2/.git/hooks/pre-push"
after_agent=$(fingerprint "$W/u2")
say "user repo fingerprint before=$before after-agent=$after_agent"
say "agent's 'git push' with no remote: $(git -C "$W/t2" push 2>&1 | head -1)"
say "markers after agent: $(markers)"
# The harness collects the result by fetching from the task clone (upload-pack runs there).
hgit -C "$W/repos/u2.git" fetch -q "$W/t2" "+HEAD:refs/fusor/tasks/t2"
say "harness fetch from task clone: exit $? ; markers: $(markers)"
bare_after=$(cat "$W/repos/u2.git/config"; ls "$W/repos/u2.git/hooks"; git -C "$W/repos/u2.git" for-each-ref | grep -v refs/fusor/)
bare_after=$(printf '%s' "$bare_after" | shasum | cut -c1-12)
say "harness repo config/hooks/refs before=$bare_before after=$bare_after (task ref excluded)"
# The user takes the result from the harness repo and merges it.
git -C "$W/u2" fetch -q "$W/repos/u2.git" refs/fusor/tasks/t2
user_acts "$W/u2" FETCH_HEAD
say "stash entries left in user repo: $(git -C "$W/u2" stash list | wc -l | tr -d ' ')"
say "user merged agent.txt: $(test -f "$W/u2/agent.txt" && echo yes || echo no)"
say "markers after user acts: $(markers)"
say "the harness running porcelain git in the task clone with its own config (no -c override):"
git -C "$W/t2" status --porcelain > /dev/null 2>&1
say "  markers: $(markers)"
rm -f "$M"/*
say

say "== Push by path: no remote is not a boundary without a sandbox =="
make_user "$W/u3"
hgit clone -q --bare --no-local "$W/u3" "$W/repos/u3.git"
hgit clone -q --shared "$W/repos/u3.git" "$W/t3"
hgit -C "$W/t3" remote remove origin
git -C "$W/t3" push -q "$W/u3" HEAD:refs/heads/pushed-by-agent 2>&1
say "push to user repo by path: exit $? ; user branches: $(git -C "$W/u3" branch --format='%(refname:short)' | tr '\n' ' ')"
say

say "== Hardlinked objects: an in-place write through the task clone =="
corrupt_one() {  # make the shared file writable and overwrite bytes in place
    local f=$1
    chmod u+w "$f"
    printf 'XXXXXXXXXXXXXXXX' | dd of="$f" bs=1 seek=12 conv=notrunc 2> /dev/null
}
make_user "$W/u4"
hgit clone -q --local "$W/u4" "$W/t4"
f=$(find "$W/t4/.git/objects" -type f -links +1 | head -1)
say "clone --local straight from the user repo: $(find "$W/t4/.git/objects" -type f -links +1 | wc -l | tr -d ' ') object files share an inode with the user repo"
corrupt_one "$f"
say "  user repo fsck after the agent's write: $(git -C "$W/u4" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo CORRUPT)"
make_user "$W/u5"
hgit clone -q --bare --no-local "$W/u5" "$W/repos/u5.git"
hgit clone -q --local "$W/repos/u5.git" "$W/t5"
hgit clone -q --shared "$W/repos/u5.git" "$W/t6"
say "clone --local from the harness repo: $(find "$W/t5/.git/objects" -type f -links +1 | wc -l | tr -d ' ') object files share an inode with the harness repo"
corrupt_one "$(find "$W/t5/.git/objects" -type f -links +1 | head -1)"
say "  harness repo fsck: $(git -C "$W/repos/u5.git" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo CORRUPT); user repo fsck: $(git -C "$W/u5" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo CORRUPT)"
say "clone --shared from the harness repo: $(find "$W/t6/.git/objects" -type f -links +1 | wc -l | tr -d ' ') shared inodes; objects borrowed through $(cat "$W/t6/.git/objects/info/alternates")"
say

say "== Hazard of --shared: the harness repo prunes what a task clone borrows =="
make_user "$W/u7"
hgit clone -q --bare --no-local "$W/u7" "$W/repos/u7.git"
hgit -C "$W/repos/u7.git" branch -q doomed7 main     # the commits two tasks start from
hgit -C "$W/repos/u7.git" branch -q doomed8 main~1
hgit clone -q --shared --branch doomed7 "$W/repos/u7.git" "$W/t7"
hgit clone -q --shared --branch doomed8 "$W/repos/u7.git" "$W/t8"
hgit -C "$W/t7" remote remove origin; hgit -C "$W/t8" remote remove origin
hgit -C "$W/repos/u7.git" update-ref refs/fusor/base/t8 doomed8   # the harness pins t8's base
hgit -C "$W/repos/u7.git" branch -q -D doomed7 doomed8
# Make main no longer reach the task's base: rewrite main to a root commit.
root=$(echo rewritten | git -C "$W/repos/u7.git" commit-tree "$(git -C "$W/repos/u7.git" mktree < /dev/null)")
hgit -C "$W/repos/u7.git" update-ref refs/heads/main "$root"
hgit -C "$W/repos/u7.git" reflog expire --expire=now --all
hgit -C "$W/repos/u7.git" gc -q --prune=now
say "unpinned task clone after harness gc: $(git -C "$W/t7" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo BROKEN)"
say "pinned task clone after harness gc:   $(git -C "$W/t8" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo BROKEN)"
