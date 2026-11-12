#!/usr/bin/env python3
"""Capture a task's worktree into the harness repo without giving git the worktree.

Prototype of rule 2 for the task-clone spike. Run it with `python3 -I`.

  capture.py --harness-repo REPO.git --task DIR --base SHA --ref REF [--cache FILE]

Fusor walks the task directory itself. It opens every directory and file relative to its
parent's file descriptor with O_NOFOLLOW, so a path swapped for a symlink mid-walk is refused
rather than followed. It records symlinks as links, skips every entry named `.git`, keeps a
gitlink of the base tree as it was without entering that directory, and captures any other
embedded repository as plain files. It skips FIFOs, sockets and devices. Git sees only a
fast-import stream: it runs with GIT_DIR set to the harness repo, no work tree, no system or
global config, an empty HOME, and a working directory outside the task. Nothing in the task
directory is read by git, so no config, attributes, hooks or filters from there can run.

With --cache, a stat cache (device, inode, size, mtime, ctime, mode) lets unchanged files
reuse their blob id instead of being read and sent again. The agent cannot restore a
file's ctime, so a rewrite always shows as a change. The cache belongs with the harness
repo, never in the task directory.

Prints the commit id, then one line per flagged path.
"""

import argparse
import hashlib
import json
import os
import stat
import subprocess
import sys
import tempfile
import time

GITLINK = "160000"


def harness_git(repo, empty, *argv, data=None):
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "GIT_DIR": repo,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "HOME": empty,
        "LC_ALL": "C",
    }
    return subprocess.run(["git", *argv], cwd=empty, env=env, input=data,
                          capture_output=True, check=True).stdout


def quote(path):
    """fast-import path syntax: C-style quoting when needed."""
    if any(c in path for c in '\n"\\') or path.startswith(" "):
        return '"' + path.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'
    return path


def blob_id(data):
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


class Capture:
    def __init__(self, base_gitlinks, cache):
        self.base_gitlinks = base_gitlinks  # path -> sha
        self.old = cache
        self.new = {}
        self.cmds = []  # bytes chunks of the fast-import stream, file commands only
        self.flags = []

    def walk(self, dfd, prefix):
        for name in sorted(os.listdir(dfd)):
            if name == ".git":
                continue  # never captured, never read
            path = prefix + name
            st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
            if stat.S_ISDIR(st.st_mode):
                if path in self.base_gitlinks:
                    self.add_gitlink(path, dfd, name)
                    continue
                try:
                    sub = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=dfd)
                except OSError as e:
                    self.flags.append(f"refused {path}: {e.strerror}")
                    continue
                try:
                    if ".git" in os.listdir(sub):
                        self.flags.append(f"embedded repo captured as plain files: {path}")
                    self.walk(sub, path + "/")
                finally:
                    os.close(sub)
            elif stat.S_ISLNK(st.st_mode):
                target = os.readlink(name, dir_fd=dfd).encode()
                self.emit("120000", path, target, None)
            elif stat.S_ISREG(st.st_mode):
                mode = "100755" if st.st_mode & 0o111 else "100644"
                key = [st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns, st.st_mode]
                hit = self.old.get(path)
                if hit and hit[:-1] == key:
                    self.cmds.append(f"M {mode} {hit[-1]} {quote(path)}\n".encode())
                    self.new[path] = hit
                    continue
                fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
                try:
                    if not stat.S_ISREG(os.fstat(fd).st_mode):
                        self.flags.append(f"refused {path}: changed type during capture")
                        continue
                    with os.fdopen(fd, "rb", closefd=False) as f:
                        data = f.read()
                finally:
                    os.close(fd)
                self.emit(mode, path, data, key)
            else:
                self.flags.append(f"skipped {path}: not a file, directory or symlink")

    def add_gitlink(self, path, dfd, name):
        # The base's gitlink stays as it was; the directory is not entered and nothing in it
        # is captured or run.
        self.cmds.append(f"M {GITLINK} {self.base_gitlinks[path]} {quote(path)}\n".encode())
        try:
            sub = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=dfd)
        except OSError:
            return
        try:
            if os.listdir(sub):
                self.flags.append(f"submodule contents not captured: {path}")
        finally:
            os.close(sub)

    def emit(self, mode, path, data, key):
        self.cmds.append(f"M {mode} inline {quote(path)}\ndata {len(data)}\n".encode())
        self.cmds.append(data + b"\n")
        if key is not None:
            self.new[path] = key + [blob_id(data)]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--harness-repo", required=True)
    p.add_argument("--task", required=True)
    p.add_argument("--base", required=True)
    p.add_argument("--ref", required=True)
    p.add_argument("--cache")
    a = p.parse_args()
    repo = os.path.realpath(a.harness_repo)
    with tempfile.TemporaryDirectory() as empty:
        base = harness_git(repo, empty, "rev-parse", "--verify", a.base + "^{commit}").decode().strip()
        gitlinks = {}
        for entry in harness_git(repo, empty, "ls-tree", "-r", "-z", base).split(b"\0"):
            if entry.startswith(GITLINK.encode()):
                meta, path = entry.split(b"\t", 1)
                gitlinks[path.decode()] = meta.split()[2].decode()
        cache = {}
        if a.cache and os.path.exists(a.cache):
            with open(a.cache) as f:
                cache = json.load(f)
        cap = Capture(gitlinks, cache)
        root = os.open(a.task, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            cap.walk(root, "")
        finally:
            os.close(root)
        msg = b"fusor capture"
        head = (f"commit {a.ref}\nmark :1\n"
                f"committer Fusor <fusor@example.invalid> {int(time.time())} +0000\n"
                f"data {len(msg)}\n").encode() + msg + f"\nfrom {base}\ndeleteall\n".encode()
        harness_git(repo, empty, "fast-import", "--quiet", "--force",
                    data=head + b"".join(cap.cmds) + b"\n")
        commit = harness_git(repo, empty, "rev-parse", a.ref).decode().strip()
    if a.cache:
        with open(a.cache, "w") as f:
            json.dump(cap.new, f)
    print(commit)
    for line in cap.flags:
        print("flag:", line)


if __name__ == "__main__":
    sys.exit(main())
