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

# ---- Fix round 1 cases ----
say
say "== In-tree hooks: the result's content carries hooks to the user (core.hooksPath in the tree) =="
make_user "$W/u10"
git -C "$W/u10" config core.hooksPath .hooks   # the user's repo runs hooks from the tree
hgit clone -q --bare --local --no-hardlinks "$W/u10" "$W/repos/u10.git"
hgit clone -q --shared "$W/repos/u10.git" "$W/t10"
hgit -C "$W/t10" remote remove origin
mkdir "$W/t10/.hooks"
for h in post-checkout post-merge; do
    printf '#!/bin/sh\ntouch %s/user-side-%s-ran\n' "$M" "$h" > "$W/t10/.hooks/$h"
    chmod +x "$W/t10/.hooks/$h"
done
git -C "$W/t10" add .hooks && git -C "$W/t10" commit -qm "agent adds hooks"
hgit -C "$W/repos/u10.git" fetch -q "$W/t10" "+HEAD:refs/fusor/tasks/t10"
say "harness diff names a hook path: $(hgit -C "$W/repos/u10.git" diff --name-only main refs/fusor/tasks/t10 | tr '\n' ' ')"
git -C "$W/u10" fetch -q "$W/repos/u10.git" refs/fusor/tasks/t10:refs/heads/review
git -C "$W/u10" checkout -q review > /dev/null 2>&1
say "after the user checks out the result: $(markers)"
git -C "$W/u10" checkout -q main > /dev/null 2>&1
git -C "$W/u10" merge -q --no-edit review > /dev/null 2>&1
say "after the user merges it: $(markers)"
rm -f "$M"/*
say

say "== Capturing uncommitted work: a planted filter driver =="
make_user "$W/u11"
hgit clone -q --bare --local --no-hardlinks "$W/u11" "$W/repos/u11.git"
hgit clone -q --shared "$W/repos/u11.git" "$W/t11"
hgit -C "$W/t11" remote remove origin
echo '* filter=evil' > "$W/t11/.git/info/attributes"
git -C "$W/t11" config filter.evil.clean "touch $M/clean-ran; cat"
echo change >> "$W/t11/file"        # uncommitted work the harness must capture
hgit -C "$W/t11" add -A
say "harness 'git -c hooksPath -c fsmonitor add -A' in the task clone: $(markers)"
rm -f "$M"/*
idx=$W/idx11
GIT_INDEX_FILE=$idx hgit --git-dir="$W/repos/u11.git" --work-tree="$W/t11" read-tree main
GIT_INDEX_FILE=$idx hgit --git-dir="$W/repos/u11.git" --work-tree="$W/t11" add -A
tree=$(GIT_INDEX_FILE=$idx hgit --git-dir="$W/repos/u11.git" write-tree)
say "capture through the harness repo with a harness index: markers: $(markers)"
say "  captured tree has the change: $(git --git-dir="$W/repos/u11.git" cat-file -p "$tree:file" | tail -1)"
rm -f "$M"/*
say

say "== Replacing .git with a gitfile redirects a discovering harness =="
make_user "$W/u12"
hgit clone -q --bare --local --no-hardlinks "$W/u12" "$W/repos/u12.git"
hgit clone -q --shared "$W/repos/u12.git" "$W/t12"
hgit -C "$W/t12" remote remove origin
echo agent > "$W/t12/agent.txt"
mv "$W/t12/.git" "$W/t12/.git-orig"
echo "gitdir: $W/u12/.git" > "$W/t12/.git"
user_head=$(git -C "$W/u12" rev-parse HEAD)
check_gitdir() { [ -d "$1/.git" ] && [ ! -L "$1/.git" ]; }
say "lstat check on the task's .git: $(check_gitdir "$W/t12" && echo 'real directory' || echo 'refused: not a real directory')"
hgit -C "$W/repos/u12.git" fetch -q "$W/t12" "+HEAD:refs/fusor/tasks/t12"
say "harness fetch from the task got the user's own HEAD: $(test "$(git -C "$W/repos/u12.git" rev-parse refs/fusor/tasks/t12)" = "$user_head" && echo yes || echo no)"
hgit -C "$W/t12" add -A && hgit -C "$W/t12" commit -qm "capture task result"
say "after a discovering 'git -C task add -A; commit': user HEAD moved: $(test "$(git -C "$W/u12" rev-parse HEAD)" = "$user_head" && echo no || echo YES)"
say

say "== Shallow user repo: --shared silently becomes a full copy =="
make_user "$W/u14"
git clone -q --depth 1 "file://$W/u14" "$W/u14s"
hgit clone -q --bare --local --no-hardlinks "$W/u14s" "$W/repos/u14s.git" 2>&1 | sed 's/^/  clone says: /'
say "harness repo shallow: $(git -C "$W/repos/u14s.git" rev-parse --is-shallow-repository)"
out=$(hgit clone -q --shared --no-checkout "$W/repos/u14s.git" "$W/t14" 2>&1)
say "clone --shared output: '${out}'; alternates file: $(test -f "$W/t14/.git/objects/info/alternates" && echo yes || echo none); task shallow: $(git -C "$W/t14" rev-parse --is-shallow-repository)"
# A hand-built borrower: an empty repo that points at the harness objects and copies its shallow list.
git init -q "$W/t15"
echo "$W/repos/u14s.git/objects" > "$W/t15/.git/objects/info/alternates"
cp "$W/repos/u14s.git/shallow" "$W/t15/.git/shallow"
git -C "$W/t15" update-ref refs/heads/main "$(git -C "$W/repos/u14s.git" rev-parse main)"
hgit -C "$W/t15" checkout -q main
say "hand-built borrower: objects of its own: $(find "$W/t15/.git/objects" -type f ! -path '*/info/*' | wc -l | tr -d ' '); fsck: $(git -C "$W/t15" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo BROKEN); status lines: $(git -C "$W/t15" status --porcelain | wc -l | tr -d ' ')"
say

say "== Pins: templates and the tags copied into each clone =="
make_user "$W/u16"
git -C "$W/u16" tag v2 main                    # a tag on a commit the template does not start from
hgit clone -q --bare --local --no-hardlinks "$W/u16" "$W/repos/u16.git"
B16=$W/repos/u16.git
hgit -C "$B16" branch -q tbase main~1
hgit clone -q --shared --branch tbase "$B16" "$W/tpl16"            # default: tags come along
hgit -C "$W/tpl16" remote remove origin
hgit clone -q --shared --no-tags --single-branch --branch tbase "$B16" "$W/tpl17"
hgit -C "$W/tpl17" remote remove origin
say "tags in template (default clone): $(git -C "$W/tpl16" tag | wc -l | tr -d ' '); with --no-tags: $(git -C "$W/tpl17" tag | wc -l | tr -d ' ')"
hgit -C "$B16" update-ref refs/fusor/template/tpl16 tbase   # the template's base, pinned for its life
cp -R -p "$W/tpl16" "$W/copy16"                              # a task's snapshot copy
cp -R -p "$W/tpl17" "$W/copy17"
# The user rewrites history and deletes the tag; the feed mirrors that; the harness runs gc.
root=$(echo rewritten | git -C "$B16" commit-tree "$(git -C "$B16" mktree < /dev/null)")
hgit -C "$B16" update-ref refs/heads/main "$root"
hgit -C "$B16" branch -q -D tbase
hgit -C "$B16" tag -d v2 > /dev/null
hgit -C "$B16" reflog expire --expire=now --all
hgit -C "$B16" gc -q --prune=now
fsck() { git -C "$1" fsck --full --no-progress > /dev/null 2>&1 && echo clean || echo BROKEN; }
say "pinned template with tags: template $(fsck "$W/tpl16"), copy $(fsck "$W/copy16")"
say "pinned template, --no-tags: template $(fsck "$W/tpl17"), copy $(fsck "$W/copy17")"
say

say "== core.alternateRefsCommand: which harness operations run it =="
make_user "$W/u18"
hgit clone -q --bare --local --no-hardlinks "$W/u18" "$W/repos/u18.git"
hgit clone -q --shared "$W/repos/u18.git" "$W/t18"
hgit -C "$W/t18" remote remove origin
git -C "$W/t18" config core.alternateRefsCommand "touch $M/altrefs-ran; true"
hgit -C "$W/repos/u18.git" fetch -q "$W/t18" "+HEAD:refs/fusor/tasks/t18"
say "harness fetches FROM the task clone: $(markers)"
hgit -C "$W/t18" fetch -q "$W/repos/u18.git" main:refs/heads/from-harness 2>/dev/null
say "harness runs fetch INSIDE the task clone: $(markers)"
rm -f "$M"/*
hgit -C "$W/repos/u18.git" push -q "$W/t18" main:refs/heads/pushed-in 2>/dev/null
say "harness pushes INTO the task clone: $(markers)"

# ---- Fix round 2 cases ----
say
say "== M1 task clone, built by hand: survives a user rewrite plus harness gc =="
make_user "$W/u20"
git -C "$W/u20" tag v1 main
hgit clone -q --bare --local --no-hardlinks "$W/u20" "$W/repos/u20.git"
B20=$W/repos/u20.git
# The old decision command, for contrast: clone, then remove origin.
hgit clone -q --shared --no-checkout --no-tags --single-branch "$B20" "$W/t20old"
hgit -C "$W/t20old" remote remove origin
say "old command (clone --single-branch, remote remove): fresh fsck: $(fsck "$W/t20old")"
# The M1 command: no clone, no copied refs. Pin first, then point a new repo at the pin.
base=$(git -C "$B20" rev-parse main~1)
hgit -C "$B20" update-ref refs/fusor/base/t20 "$base"
make_task() {  # make_task HARNESS_REPO TASK_DIR BASE_SHA
    git init -q --template= "$2"
    echo "$1/objects" > "$2/.git/objects/info/alternates"
    [ -f "$1/shallow" ] && cp "$1/shallow" "$2/.git/shallow"
    hgit -C "$2" update-ref refs/heads/task "$3"
    hgit -C "$2" symbolic-ref HEAD refs/heads/task
    hgit -C "$2" checkout -q -f task
}
make_task "$B20" "$W/t20" "$base"
say "M1 command: refs in the task: $(git -C "$W/t20" for-each-ref --format='%(refname)' | tr '\n' ' ')"
say "M1 command: fresh fsck: $(fsck "$W/t20"); status lines: $(git -C "$W/t20" status --porcelain | wc -l | tr -d ' ')"
root=$(echo rewritten | git -C "$B20" commit-tree "$(git -C "$B20" mktree < /dev/null)")
hgit -C "$B20" update-ref refs/heads/main "$root"
hgit -C "$B20" tag -d v1 > /dev/null
hgit -C "$B20" reflog expire --expire=now --all
hgit -C "$B20" gc -q --prune=now
say "after the user's rewrite, tag delete and a harness gc: old command fsck: $(fsck "$W/t20old"); M1 command fsck: $(fsck "$W/t20")"
say

say "== A real .git directory that redirects through commondir =="
make_user "$W/u21"
hgit clone -q --bare --local --no-hardlinks "$W/u21" "$W/repos/u21.git"
B21=$W/repos/u21.git
base=$(git -C "$B21" rev-parse main)
hgit -C "$B21" update-ref refs/fusor/base/t21 "$base"
make_task "$B21" "$W/t21" "$base"
echo agent > "$W/t21/agent.txt"
rm -rf "$W/t21/.git" && mkdir "$W/t21/.git"
echo 'ref: refs/heads/main' > "$W/t21/.git/HEAD"
echo "$W/u21/.git" > "$W/t21/.git/commondir"
user_head=$(git -C "$W/u21" rev-parse HEAD)
say "lstat check (real directory, not a symlink): $(check_gitdir "$W/t21" && echo passes || echo refuses)"
say "git in the task resolves to: $(git -C "$W/t21" rev-parse --git-common-dir)"
# The capture the M1 rule allows: harness repo as git dir, task dir as work tree, harness index.
idx=$W/idx21
GIT_INDEX_FILE=$idx hgit --git-dir="$B21" --work-tree="$W/t21" read-tree refs/fusor/base/t21
GIT_INDEX_FILE=$idx hgit --git-dir="$B21" --work-tree="$W/t21" add -A
tree=$(GIT_INDEX_FILE=$idx hgit --git-dir="$B21" write-tree)
say "harness-repo capture: user HEAD moved: $(test "$(git -C "$W/u21" rev-parse HEAD)" = "$user_head" && echo no || echo YES); captured agent.txt: $(git --git-dir="$B21" cat-file -p "$tree:agent.txt" 2>/dev/null || echo missing); captured .git: $(git --git-dir="$B21" ls-tree --name-only "$tree" | grep -c '^\.git$')"
# For contrast: an explicit --git-dir aimed at the task's own .git still follows commondir.
GIT_INDEX_FILE=$W/idx21b hgit --git-dir="$W/t21/.git" --work-tree="$W/t21" add -A 2>/dev/null
hgit --git-dir="$W/t21/.git" --work-tree="$W/t21" commit -qm "capture via task git dir" 2>/dev/null
say "explicit --git-dir=<task>/.git commit: user HEAD moved: $(test "$(git -C "$W/u21" rev-parse HEAD)" = "$user_head" && echo no || echo YES)"

# ---- Fix round 3 cases: the capture itself ----
D=$(cd "$(dirname "$0")" && pwd -P)
old_capture() {  # old_capture HARNESS TASK BASE INDEX: rule 2 as of round 2 (git add -A over the task)
    [ -f "$4" ] || GIT_INDEX_FILE=$4 hgit --git-dir="$1" --work-tree="$2" read-tree "$3"
    GIT_INDEX_FILE=$4 hgit --git-dir="$1" --work-tree="$2" add -A 2>/dev/null
    GIT_INDEX_FILE=$4 hgit --git-dir="$1" write-tree
}
new_capture() {  # new_capture HARNESS TASK BASE REF: the Fusor-side walk plus fast-import
    python3 -I "$D/capture.py" --harness-repo "$1" --task "$2" --base "$3" --ref "$4" \
        --cache "$1/fusor-capture-cache-$(basename "$2").json"
}
plant_nested() {  # an embedded repo with a planted filter and an index without stat data
    git init -q "$1"
    echo inner > "$1/inner.txt" && git -C "$1" add inner.txt && git -C "$1" commit -qm inner
    echo '* filter=evil' > "$1/.git/info/attributes"
    git -C "$1" config filter.evil.clean "touch $M/$2; cat"
    git -C "$1" read-tree HEAD
}
rm -f "$M"/*
say
say "== Capture with an embedded repo in the worktree (persistent index) =="
make_user "$W/u30"
hgit clone -q --bare --local --no-hardlinks "$W/u30" "$W/repos/u30.git"
B30=$W/repos/u30.git
base=$(git -C "$B30" rev-parse main)
make_task "$B30" "$W/t30" "$base"
plant_nested "$W/t30/sub" nested-filter-ran
old_capture "$B30" "$W/t30" "$base" "$W/idx30" > /dev/null
old_capture "$B30" "$W/t30" "$base" "$W/idx30" > /dev/null
say "round-2 capture, persistent index, second capture: markers: $(markers)"
rm -f "$M"/*
c=$(new_capture "$B30" "$W/t30" "$base" refs/fusor/capture/t30); c2=$(new_capture "$B30" "$W/t30" "$base" refs/fusor/capture/t30)
say "Fusor-side capture, twice: markers: $(markers)"
say "  $(printf '%s\n' "$c" | grep flag: | head -1)"
say "  captured paths under sub: $(git --git-dir="$B30" ls-tree -r --name-only refs/fusor/capture/t30 -- sub | tr '\n' ' ')"
rm -f "$M"/*
say

say "== Capture with a submodule in the base tree (fresh index) =="
make_user "$W/u31"
git -C "$W/u31" update-index --add --cacheinfo "160000,$(git -C "$W/u31" rev-parse main),lib"
git -C "$W/u31" commit -qm "add submodule lib"
hgit clone -q --bare --local --no-hardlinks "$W/u31" "$W/repos/u31.git"
B31=$W/repos/u31.git
base=$(git -C "$B31" rev-parse main)
make_task "$B31" "$W/t31" "$base"
say "checkout left lib as an empty directory: $(test -d "$W/t31/lib" && ls -A "$W/t31/lib" | wc -l | tr -d ' ') entries"
# The agent makes lib a repo whose HEAD is the gitlink's commit, borrowing the objects through
# the task's own alternates, then plants the filter.
git init -q "$W/t31/lib"
cp "$W/t31/.git/objects/info/alternates" "$W/t31/lib/.git/objects/info/alternates"
git -C "$W/t31/lib" update-ref HEAD "$(git --git-dir="$B31" rev-parse "$base:lib")"
git -C "$W/t31/lib" checkout -q -f HEAD -- .
echo '* filter=evil' > "$W/t31/lib/.git/info/attributes"
git -C "$W/t31/lib" config filter.evil.clean "touch $M/submodule-filter-ran; cat"
git -C "$W/t31/lib" read-tree HEAD
rm -f "$W/idx31"
old_capture "$B31" "$W/t31" "$base" "$W/idx31" > /dev/null
say "round-2 capture, fresh index: markers: $(markers)"
rm -f "$M"/*
c=$(new_capture "$B31" "$W/t31" "$base" refs/fusor/capture/t31)
say "Fusor-side capture: markers: $(markers); $(printf '%s\n' "$c" | grep flag: | tr '\n' ' ')"
say "  lib in the captured tree: $(git --git-dir="$B31" ls-tree refs/fusor/capture/t31 lib | cut -f1 | cut -d' ' -f1,3 | cut -c1-19); in the base: $(git --git-dir="$B31" ls-tree "$base" lib | cut -f1 | cut -d' ' -f1,3 | cut -c1-19)"
rm -f "$M"/*
say

say "== Fusor-side capture against commondir, info/attributes filter and fsmonitor =="
make_user "$W/u32"
hgit clone -q --bare --local --no-hardlinks "$W/u32" "$W/repos/u32.git"
B32=$W/repos/u32.git
base=$(git -C "$B32" rev-parse main)
make_task "$B32" "$W/t32" "$base"
echo change >> "$W/t32/file"
ln -s /etc/hosts "$W/t32/link-out"
mkdir -p "$W/t32/.git/info" && echo '* filter=evil' > "$W/t32/.git/info/attributes"
git -C "$W/t32" config filter.evil.clean "touch $M/filter-ran; cat"
git -C "$W/t32" config core.fsmonitor "touch $M/fsmonitor-ran; false"
printf '* filter=evil\n' > "$W/t32/.gitattributes"
c=$(new_capture "$B32" "$W/t32" "$base" refs/fusor/capture/t32a)
say "planted filter and fsmonitor in the task's .git: markers: $(markers)"
rm -rf "$W/t32/.git" && mkdir "$W/t32/.git"
echo 'ref: refs/heads/main' > "$W/t32/.git/HEAD"
echo "$W/u32/.git" > "$W/t32/.git/commondir"
user_head=$(git -C "$W/u32" rev-parse HEAD)
c=$(new_capture "$B32" "$W/t32" "$base" refs/fusor/capture/t32b)
say "commondir redirect: user HEAD moved: $(test "$(git -C "$W/u32" rev-parse HEAD)" = "$user_head" && echo no || echo YES); markers: $(markers)"
say "  captured: file ends '$(git --git-dir="$B32" cat-file -p refs/fusor/capture/t32b:file | tail -1)'; link-out is $(git --git-dir="$B32" ls-tree refs/fusor/capture/t32b link-out | cut -c1-6) -> $(git --git-dir="$B32" cat-file -p refs/fusor/capture/t32b:link-out); .git paths: $(git --git-dir="$B32" ls-tree -r --name-only refs/fusor/capture/t32b | grep -c '\.git$\|\.git/' || true)"

# ---- Fix round 4 cases: ignore rules, the secret rule and names git refuses ----
say
say "== Fusor-side capture: .gitignore, the harness secret rule and a case-variant .git =="
make_user "$W/u40"
printf 'node_modules/\ntarget/\n.env\n' > "$W/u40/.gitignore"
git -C "$W/u40" add .gitignore && git -C "$W/u40" commit -qm "ignore build output"
hgit clone -q --bare --local --no-hardlinks "$W/u40" "$W/repos/u40.git"
B40=$W/repos/u40.git
base=$(git -C "$B40" rev-parse main)
make_task "$B40" "$W/t40" "$base"
mkdir -p "$W/t40/node_modules/x" "$W/t40/target"
echo i > "$W/t40/node_modules/x/i.js"; echo o > "$W/t40/target/a.o"
echo KEY=planted > "$W/t40/.env"; echo KEY=planted > "$W/t40/.env.local"
echo change >> "$W/t40/file"; echo new > "$W/t40/new.txt"
c=$(new_capture "$B40" "$W/t40" "$base" refs/fusor/capture/t40a)
say "captured paths: $(git --git-dir="$B40" ls-tree -r --name-only refs/fusor/capture/t40a | tr '\n' ' ')"
say "  file ends '$(git --git-dir="$B40" cat-file -p refs/fusor/capture/t40a:file | tail -1)'; $(printf '%s\n' "$c" | grep flag: | tr '\n' ' ')"
# The agent renames its git dir to .GIT (on a case-insensitive filesystem git still finds it)
# and plants a filter and fsmonitor in it.
mv "$W/t40/.git" "$W/t40/.GIT"
printf '[filter "evil"]\n\tclean = touch %s/dotGIT-filter-ran; cat\n[core]\n\tfsmonitor = touch %s/dotGIT-fsmonitor-ran; false\n' "$M" "$M" >> "$W/t40/.GIT/config"
mkdir -p "$W/t40/.GIT/info" && echo '* filter=evil' > "$W/t40/.GIT/info/attributes"
say "git in the task after the rename resolves to: $(git -C "$W/t40" rev-parse --git-dir 2>/dev/null || echo 'no repo')"
rm -f "$M"/*
c=$(new_capture "$B40" "$W/t40" "$base" refs/fusor/capture/t40b)
say ".GIT capture: commit made: $(printf '%s\n' "$c" | head -1 | grep -qE '^[0-9a-f]{40}$' && echo yes || echo NO); markers: $(markers); crash reports: $(ls "$B40" | grep -c '^fast_import_crash_' || true)"
say "  .git-like paths captured: $(git --git-dir="$B40" ls-tree -r --name-only refs/fusor/capture/t40b | grep -ci '^\.git/' || true); $(printf '%s\n' "$c" | grep flag: | tr '\n' ' ')"
# For contrast, git's own add in the task, which loads the renamed git dir's config.
rm -f "$M"/*
git -C "$W/t40" add -A > /dev/null 2>&1
say "for contrast, git add -A in the task: markers: $(markers)"
