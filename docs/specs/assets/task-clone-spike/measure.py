#!/usr/bin/env python3
"""Task-clone spike: time and size per-task clones and setup-snapshot copies.

Usage (run with `python3 -I`):
  measure.py clones    --work DIR --user DIR --repos linux,cargo,axios [--reps 3]
  measure.py snapshots --work DIR --user DIR --repos axios:node_modules,fusor:target
                       --methods clonefile-dir,cp-clone,cp-plain [--reps 3]

`--user DIR` holds the stand-in user repos, one directory per name. `--work DIR` must be
on the filesystem under test; everything the script creates lives under it. Results are
printed as one JSON object per line.

"New disk" is the drop in free space on the filesystem after a sync, so it counts what a
copy really allocates (clones, reflinks and hardlinks share blocks). Other writers on the
same filesystem add noise, so small figures (under ~20 MB) are within the noise.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))

# The harness runs git with no system or global config and with hooks off.
GIT_ENV = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
GIT = ["git", "-c", "core.hooksPath=" + os.devnull, "-c", "core.fsmonitor=false"]


def run(argv, cwd=None):
    t = time.perf_counter()
    subprocess.run(argv, cwd=cwd, env=GIT_ENV, check=True, stdout=subprocess.DEVNULL)
    return time.perf_counter() - t


def free_bytes(path):
    os.sync()
    time.sleep(1.0)  # let the filesystem settle its free-space count
    st = os.statvfs(path)
    return st.f_bavail * st.f_frsize


def du_bytes(*paths):
    """Allocated bytes; a hardlinked inode is counted once across all paths."""
    out = subprocess.run(["du", "-sk", "-c", *paths], capture_output=True, text=True, check=True)
    return int(out.stdout.strip().splitlines()[-1].split()[0]) * 1024


def nfiles(path):
    return sum(len(f) + len(d) for _, d, f in os.walk(path))


def rm(path):
    if os.path.lexists(path):
        subprocess.run(["chmod", "-R", "u+w", path], check=False)
        shutil.rmtree(path)


def emit(**row):
    print(json.dumps(row), flush=True)


def bare_path(work, user_repo):
    # ~/.fusor/repos/<hash>.git, keyed by the user repo's real path.
    h = hashlib.sha256(os.path.realpath(user_repo).encode()).hexdigest()[:16]
    return os.path.join(work, "repos", h + ".git")


def make_bare(work, user_repo):
    bare = bare_path(work, user_repo)
    if os.path.exists(bare):
        return bare, None
    os.makedirs(os.path.dirname(bare), exist_ok=True)
    f0 = free_bytes(work)
    # "copy" copies the object files as they are and "no-local" re-packs them through the
    # pack protocol; neither shares an inode with the user's repo. "hardlink" does, and is
    # measured only for comparison.
    flags = {"copy": ["--local", "--no-hardlinks"], "hardlink": ["--local"],
             "no-local": ["--no-local"]}[BARE_MODE]
    t = run(GIT + ["clone", "--quiet", "--bare", *flags, user_repo, bare])
    run(GIT + ["-C", bare, "config", "gc.auto", "0"])
    return bare, dict(seconds=round(t, 3), new_mb=round((f0 - free_bytes(work)) / 1e6, 1),
                      du_mb=round(du_bytes(bare) / 1e6, 1))


CLONE_METHODS = {
    "local-hardlink": ["--local"],
    "local-copy": ["--local", "--no-hardlinks"],
    "shared": ["--shared"],
    "no-local": ["--no-local"],
}


def cmd_clones(a):
    for name in a.repos.split(","):
        user = os.path.join(a.user, name)
        bare, made = make_bare(a.work, user)
        if made:
            emit(kind="bare", repo=name, mode=BARE_MODE, **made)
        # Incremental feed: a new user commit, then a fetch into the harness repo.
        tmp = os.path.join(a.work, "feed-" + name)
        rm(tmp)
        run(GIT + ["clone", "--quiet", "--shared", user, tmp])
        run(GIT + ["-C", tmp, "-c", "user.name=s", "-c", "user.email=s@x", "commit",
                   "--quiet", "--allow-empty", "-m", "feed"])
        feed = run(GIT + ["-C", bare, "fetch", "--quiet", tmp, "+HEAD:refs/heads/feed"])
        run(GIT + ["-C", bare, "update-ref", "-d", "refs/heads/feed"])
        rm(tmp)
        emit(kind="feed", repo=name, seconds=round(feed, 3))
        bare_du = du_bytes(bare)
        for method, flags in CLONE_METHODS.items():
            for rep in range(a.reps):
                dest = os.path.join(a.work, "tasks", f"{name}-{method}-{rep}")
                rm(dest)
                os.makedirs(os.path.dirname(dest), exist_ok=True)
                f0 = free_bytes(a.work)
                t_clone = run(GIT + ["clone", "--quiet", "--no-checkout", *flags, bare, dest])
                run(GIT + ["-C", dest, "remote", "remove", "origin"])
                f1 = free_bytes(a.work)
                t_co = run(GIT + ["-C", dest, "reset", "--quiet", "--hard"])
                f2 = free_bytes(a.work)
                git_dir = os.path.join(dest, ".git")
                emit(kind="clone", repo=name, method=method, rep=rep,
                     clone_s=round(t_clone, 3), checkout_s=round(t_co, 3),
                     total_s=round(t_clone + t_co, 3),
                     gitdir_new_mb=round((f0 - f1) / 1e6, 1),
                     checkout_new_mb=round((f1 - f2) / 1e6, 1),
                     gitdir_exclusive_du_mb=round((du_bytes(bare, git_dir) - bare_du) / 1e6, 1))
                rm(dest)


def snapshot_copy(method, src, dest):
    if method == "clonefile-dir":  # one clonefile(2) call on the whole tree (macOS)
        return run([a.clonefile_bin, src, dest])
    if method == "cp-clone":  # macOS cp -c: clonefile(2) per file
        return run(["cp", "-c", "-R", "-p", src, dest])
    if method == "cp-plain":
        if sys.platform == "darwin":
            return run(["cp", "-R", "-p", src, dest])
        return run(["cp", "-a", "--reflink=never", src, dest])
    if method == "cp-reflink":  # GNU cp, Btrfs or XFS
        return run(["cp", "-a", "--reflink=always", src, dest])
    if method == "btrfs-snapshot":
        return run(["btrfs", "subvolume", "snapshot", src, dest])
    if method == "cp-hardlink":  # GNU cp -al: shares inodes, measured only as a lower bound
        return run(["cp", "-a", "-l", src, dest])
    raise SystemExit("unknown method " + method)


def cmd_snapshots(a):
    for spec in a.repos.split(","):
        name, _, extra = spec.partition(":")
        user = os.path.join(a.user, name)
        bare, made = make_bare(a.work, user)
        if made:
            emit(kind="bare", repo=name, mode=BARE_MODE, **made)
        tpl = os.path.join(a.work, "templates", name)
        if not os.path.exists(tpl):
            os.makedirs(os.path.dirname(tpl), exist_ok=True)
            if "btrfs-snapshot" in a.methods:
                # A snapshot needs a subvolume; git clones into the empty directory.
                subprocess.run(["btrfs", "-q", "subvolume", "create", tpl], check=True)
            run(GIT + ["clone", "--quiet", "--shared", bare, tpl])
            run(GIT + ["-C", tpl, "remote", "remove", "origin"])
            if extra:  # the setup output (node_modules, target), copied in from the user repo
                copier = ["cp", "-c", "-R", "-p"] if sys.platform == "darwin" else ["cp", "-a"]
                subprocess.run(copier + [os.path.join(user, extra), os.path.join(tpl, extra)],
                               check=True)
            # Settle the index so the template's own status is clean and fast.
            run(GIT + ["-C", tpl, "status", "--porcelain"])
        emit(kind="template", repo=name, files=nfiles(tpl), du_mb=round(du_bytes(tpl) / 1e6, 1))
        for method in a.methods.split(","):
            for rep in range(a.reps):
                dest = os.path.join(a.work, "snaps", f"{name}-{method}-{rep}")
                if method == "btrfs-snapshot":
                    subprocess.run(["btrfs", "-q", "subvolume", "delete", dest],
                                   stderr=subprocess.DEVNULL)
                rm(dest)
                os.makedirs(os.path.dirname(dest), exist_ok=True)
                f0 = free_bytes(a.work)
                t = snapshot_copy(method, tpl, dest)
                new = f0 - free_bytes(a.work)
                # First status after the copy: inode numbers changed, so git re-checks
                # every tracked file unless the index stat check ignores them.
                st_default = run(GIT + ["-C", dest, "status", "--porcelain"])
                dirty = subprocess.run(GIT + ["-C", dest, "status", "--porcelain"], env=GIT_ENV,
                                       capture_output=True, text=True, check=True).stdout
                emit(kind="snapshot", repo=name, method=method, rep=rep, copy_s=round(t, 3),
                     new_mb=round(new / 1e6, 1), first_status_s=round(st_default, 3),
                     dirty_lines=len(dirty.splitlines()))
                if method == "btrfs-snapshot":
                    subprocess.run(["btrfs", "-q", "subvolume", "delete", dest], check=True)
                else:
                    rm(dest)
        # Same copy once more with the minimal stat check set in the template's config.
        if a.minimal_stat:
            run(GIT + ["-C", tpl, "config", "core.checkStat", "minimal"])
            run(GIT + ["-C", tpl, "config", "core.trustctime", "false"])
            run(GIT + ["-C", tpl, "status", "--porcelain"])
            method = a.methods.split(",")[0]
            dest = os.path.join(a.work, "snaps", f"{name}-{method}-minimal")
            if method == "btrfs-snapshot":
                subprocess.run(["btrfs", "-q", "subvolume", "delete", dest],
                               stderr=subprocess.DEVNULL)
            rm(dest)
            snapshot_copy(method, tpl, dest)
            st = run(GIT + ["-C", dest, "status", "--porcelain"])
            emit(kind="snapshot-minimal-stat", repo=name, method=method,
                 first_status_s=round(st, 3))
            if method == "btrfs-snapshot":
                subprocess.run(["btrfs", "-q", "subvolume", "delete", dest], check=True)
            else:
                rm(dest)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("cmd", choices=["clones", "snapshots"])
    p.add_argument("--work", required=True)
    p.add_argument("--user", required=True)
    p.add_argument("--repos", required=True)
    p.add_argument("--reps", type=int, default=3)
    p.add_argument("--methods", default="")
    p.add_argument("--minimal-stat", action="store_true")
    p.add_argument("--clonefile-bin", default="")
    p.add_argument("--bare-mode", choices=["no-local", "copy", "hardlink"], default="no-local")
    a = p.parse_args()
    BARE_MODE = a.bare_mode
    os.makedirs(a.work, exist_ok=True)
    {"clones": cmd_clones, "snapshots": cmd_snapshots}[a.cmd](a)
