#!/usr/bin/env python3
"""Tests for capture.py, the prototype of rule 2's Fusor-side capture.

Run with `TMPDIR=<scratch> python3 -I capture_test.py`. Every repo is built under TMPDIR.
git is used as an oracle only on repos these tests build, never on a task directory.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import capture  # noqa: E402

ENV = {
    "PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": tempfile.gettempdir(), "LC_ALL": "C",
    "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid",
}


def git(*argv, cwd=None, data=None, check=True):
    return subprocess.run(["git", "-c", "core.hooksPath=/dev/null", *argv], cwd=cwd, env=ENV,
                          input=data, capture_output=True, check=check)


def write(root, rel, data=b"x\n", mode=None):
    p = os.path.join(root, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(data if isinstance(data, bytes) else data.encode())
    if mode is not None:
        os.chmod(p, mode)


class Fixture(unittest.TestCase):
    """A user repo committed from `base`, its harness repo, and a task directory (a copy of
    the user's checkout without .git) for the agent's changes."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="cap-")
        self.user = os.path.join(self.tmp, "user")
        self.harness = os.path.join(self.tmp, "harness.git")
        self.task = os.path.join(self.tmp, "task")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def make(self, base, force=()):
        git("init", "-q", "-b", "main", self.user)
        for rel, data in base.items():
            write(self.user, rel, data)
        git("add", "-A", cwd=self.user)
        if force:
            git("add", "-f", "--", *force, cwd=self.user)
        git("commit", "-qm", "base", cwd=self.user)
        git("clone", "-q", "--bare", "--no-local", self.user, self.harness)
        shutil.copytree(self.user, self.task, symlinks=True, ignore=shutil.ignore_patterns(".git"))
        self.base = git("rev-parse", "HEAD", cwd=self.user).stdout.decode().strip()

    def capture(self, *extra, ref="refs/fusor/capture/t"):
        argv = ["--harness-repo", self.harness, "--task", self.task, "--base", self.base,
                "--ref", ref, *extra]
        return capture.run(capture.parse_args(argv))

    def tree(self, ref="refs/fusor/capture/t"):
        out = git("--git-dir", self.harness, "ls-tree", "-r", "-z", "--full-tree", ref).stdout
        res = {}
        for e in out.split(b"\0"):
            if e:
                meta, path = e.split(b"\t", 1)
                res[path.decode("utf-8", "surrogateescape")] = meta.decode().split()
        return res

    def blob(self, path, ref="refs/fusor/capture/t"):
        return git("--git-dir", self.harness, "cat-file", "-p", f"{ref}:{path}").stdout


class IgnoreRules(Fixture):
    ROOT_IGNORE = "\n".join([
        "# comment", "node_modules/", "target/", "*.log", "!keep.log", "/build", "docs/**/*.tmp",
        "**/cache", "foo[0-9].txt", "\\#hash", "trail\\ ", "spaced   ", "a/**/z", "[!a]x.dat",
        "dironly/", "nested/*.o", "!override.ex", "[[:digit:]]num", "q?.txt", "/p[!q]r", "",
    ])
    NESTED_IGNORE = "!special.o\n*.bak\n"
    DEEP_IGNORE = "*\n!.gitignore\n!*.keep\n"
    EXCLUDE = "*.ex\n*.exonly\n"
    NEW = [
        "node_modules/x/i.js", "node_modules/keep.js", "target/a.o", "target/new.txt",
        "app.log", "keep.log", "sub/app.log", "sub/keep.log", "Debug.LOG", "build/out",
        "sub/build/out", "docs/a.tmp", "docs/x/y/b.tmp", "other/a.tmp", "cache/c", "x/cache/c",
        "x/cachefile", "foo1.txt", "fooa.txt", "#hash", "trail ", "trail", "spaced", "a/z",
        "a/b/c/z", "a/b/zz", "bx.dat", "ax.dat", "dironly", "sub/dironly/f", "nested/y.o",
        "nested/special.o", "nested/y.bak", "nested/deeper/x.o", "deep/sub/a.txt",
        "deep/sub/b.keep", "a.ex", "override.ex", "z.exonly", "7num", "xnum", "q1.txt",
        "q12.txt", "plain/new.txt", "p/r", "pxr",
    ]

    def check_against_git(self, icase):
        base = {".gitignore": self.ROOT_IGNORE, "nested/.gitignore": self.NESTED_IGNORE,
                "deep/sub/.gitignore": self.DEEP_IGNORE, "README": "r\n",
                "target/tracked.txt": "t\n", "nested/x.o": "o\n"}
        self.make(base, force=["target/tracked.txt", "nested/x.o"])
        for root in (self.user, self.task):
            for rel in self.NEW:
                write(root, rel, rel + "\n")
            write(root, "target/tracked.txt", "t2\n")
        write(self.user, ".git/info/exclude", self.EXCLUDE)
        write(self.harness, "info/exclude", self.EXCLUDE)
        git("config", "core.ignorecase", "true" if icase else "false", cwd=self.user)
        want = git("ls-files", "-z", "--cached", "--others", "--exclude-standard",
                   cwd=self.user).stdout.split(b"\0")
        want = {p.decode() for p in want if p}
        commit, cap = self.capture("--ignore-case" if icase else "--no-ignore-case")
        self.assertTrue(commit, cap.flags)
        self.assertEqual(set(self.tree()), want)
        self.assertEqual(self.blob("target/tracked.txt"), b"t2\n")
        return want

    def test_matches_git_case_sensitive(self):
        want = self.check_against_git(icase=False)
        self.assertIn("Debug.LOG", want)  # sanity: the corpus exercises case

    def test_matches_git_case_insensitive(self):
        want = self.check_against_git(icase=True)
        self.assertNotIn("Debug.LOG", want)

    def test_inverted_range_matches_as_git_does(self):
        # git's wildmatch: an inverted range such as z-a matches only its first character, and
        # the rest of the bracket expression still applies. It must not crash the capture.
        ignore = "[z-a]x\n[z-ab]y\n[!z-a]w\n"
        names = ["ax", "zx", "by", "ay", "qw", "x", "y"]
        self.make({".gitignore": ignore, "README": "r\n"})
        for root in (self.user, self.task):
            for n in names:
                write(root, n, n + "\n")
        want = git("ls-files", "-z", "--cached", "--others", "--exclude-standard",
                   cwd=self.user).stdout.split(b"\0")
        commit, cap = self.capture("--no-ignore-case")
        self.assertTrue(commit, cap.flags)
        self.assertEqual(set(self.tree()), {p.decode() for p in want if p})

    def test_symlinked_gitignore_is_not_followed(self):
        self.make({"README": "r\n"})
        write(self.tmp, "elsewhere", "*\n")
        os.symlink(os.path.join(self.tmp, "elsewhere"), os.path.join(self.task, ".gitignore"))
        write(self.task, "new.txt", "n\n")
        commit, cap = self.capture()
        self.assertIn("new.txt", self.tree())
        self.assertTrue(any("ignore rules not read" in f for f in cap.flags), cap.flags)


class BuildOutputAndSecrets(Fixture):
    def test_ignored_output_and_env_not_captured_but_changes_are(self):
        self.make({".gitignore": "node_modules/\ntarget/\n.env\n", "src/main.rs": "fn main() {}\n",
                   ".env.example": "KEY=\n"})
        write(self.task, "node_modules/x/i.js", "i\n")
        write(self.task, "target/a.o", "o\n")
        write(self.task, ".env", "KEY=planted-secret\n")
        write(self.task, "src/main.rs", "fn main() { println!(); }\n")   # tracked change
        write(self.task, "src/new.rs", "pub fn f() {}\n")               # unignored new file
        write(self.task, ".env.local", "KEY=planted-secret\n")          # not ignored: secret rule
        write(self.task, "conf/id_ed25519", "key\n")
        write(self.task, "conf/id_ed25519.pub", "pub\n")
        write(self.task, "certs/server.pem", "pem\n")
        write(self.task, ".env.example", "KEY=changed\n")               # tracked: kept, flagged
        commit, cap = self.capture()
        t = self.tree()
        for gone in ("node_modules/x/i.js", "target/a.o", ".env", ".env.local", "conf/id_ed25519",
                     "certs/server.pem"):
            self.assertNotIn(gone, t)
        for kept in ("src/main.rs", "src/new.rs", "conf/id_ed25519.pub", ".env.example"):
            self.assertIn(kept, t)
        self.assertEqual(self.blob("src/main.rs"), b"fn main() { println!(); }\n")
        joined = "\n".join(cap.flags)
        for path in (".env.local", "conf/id_ed25519", "certs/server.pem"):
            self.assertIn(f"refused, a secret-like name (harness rule): {path}", joined)
        self.assertIn("changed, a tracked file with a secret-like name: .env.example", joined)
        self.assertNotIn(": .env\n", joined + "\n")  # ignored, so silently left out


GIT_REJECTS_CANDIDATES = [
    ".git", ".GIT", ".Git", ".gIt", ".g‌it", "﻿.git", ".git‍", ".git.", ".git ",
    ".git. .", "git~1", "GIT~1", ".git::$INDEX_ALLOCATION", ".git:x",
]
SAFE = [".github", ".gitignore", ".gitattributes", "git", ".gitx", "x.git", ".gi", "git~2", "gitx"]


class UnsafeNames(Fixture):
    def fast_import_accepts(self, path, mode="100644"):
        repo = os.path.join(self.tmp, "probe.git")
        if not os.path.isdir(repo):
            git("init", "-q", "--bare", repo)
        p = path.encode()
        stream = (b"commit refs/heads/probe\ncommitter t <t@example.invalid> 0 +0000\ndata 0\n"
                  b"M " + mode.encode() + b" inline " + capture.quote(p) + b"\ndata 1\nx\n\n")
        r = git("--git-dir", repo, "-c", "core.protectHFS=true", "-c", "core.protectNTFS=true",
                "fast-import", "--quiet", "--force", data=stream, check=False)
        for crash in os.listdir(repo):
            if crash.startswith("fast_import_crash_"):
                os.remove(os.path.join(repo, crash))
        return r.returncode == 0

    def test_every_name_git_rejects_is_unsafe(self):
        for name in GIT_REJECTS_CANDIDATES + SAFE:
            with self.subTest(name=name):
                if not self.fast_import_accepts(name + "/f"):
                    self.assertTrue(capture.unsafe_name(name.encode()))
        for name in GIT_REJECTS_CANDIDATES:
            self.assertTrue(capture.unsafe_name(name.encode()), name)
        for name in SAFE:
            self.assertFalse(capture.unsafe_name(name.encode()), name)
            self.assertTrue(self.fast_import_accepts(name + "/f"), name)

    def test_symlink_named_gitmodules_is_unsafe(self):
        for name in (".gitmodules", ".GITMODULES", "gitmod~1"):
            if not self.fast_import_accepts(name, mode="120000"):
                self.assertTrue(capture.unsafe_name(name.encode(), is_link=True), name)
        self.assertFalse(capture.unsafe_name(b".gitmodules"))  # a regular file is fine

    def test_case_variant_git_dir_is_flagged_and_never_read(self):
        self.make({"file": "f\n"})
        git("init", "-q", self.task)                       # the task's own repo...
        os.rename(os.path.join(self.task, ".git"), os.path.join(self.task, ".GIT"))  # ...renamed
        write(self.task, "sub/.Git/HEAD", "ref: refs/heads/main\n")
        write(self.task, "sub/inner.txt", "i\n")
        write(self.task, "file", "changed\n")
        seen = []
        real_stat, real_open, real_listdir = os.stat, os.open, os.listdir

        def spy(real):
            def f(p, *a, **k):
                seen.append(os.fsdecode(p) if isinstance(p, (str, bytes)) else p)
                return real(p, *a, **k)
            return f
        with mock.patch("os.stat", spy(real_stat)), mock.patch("os.open", spy(real_open)), \
                mock.patch("os.listdir", spy(real_listdir)):
            commit, cap = self.capture()
        self.assertTrue(commit, cap.flags)
        touched = [s for s in seen if isinstance(s, str)
                   and {".GIT", ".Git"} & set(s.split(os.sep))]
        self.assertEqual(touched, [])  # no stat, open or listdir ever named either directory
        t = self.tree()
        self.assertEqual(sorted(t), ["file", "sub/inner.txt"])
        joined = "\n".join(cap.flags)
        self.assertIn("skipped, a name git treats as .git: .GIT", joined)
        self.assertIn("skipped, a name git treats as .git: sub/.Git", joined)
        self.assertIn("embedded repo captured as plain files: sub", joined)

    def test_fast_import_failure_is_flagged_and_crash_report_removed(self):
        # git 2.43's fast-import accepts even `.git/f`, so a stream it cannot parse is the
        # failure used on both versions.
        self.make({"file": "f\n"})
        with mock.patch.object(capture, "quote", lambda p: p + b"\nnot-a-command"):
            commit, cap = self.capture()
        self.assertIsNone(commit)
        self.assertTrue(any(f.startswith("capture failed in fast-import") for f in cap.flags), cap.flags)
        self.assertEqual([c for c in os.listdir(self.harness) if c.startswith("fast_import_crash_")], [])
        self.assertEqual(git("--git-dir", self.harness, "rev-parse", "--verify", "-q",
                             "refs/fusor/capture/t", check=False).returncode, 1)


class ChangesDuringTheWalk(Fixture):
    def swap_after_lstat(self, victim, action):
        real = os.stat
        done = []

        def hooked(p, *a, **k):
            st = real(p, *a, **k)
            if p == victim and k.get("dir_fd") is not None and not done:
                done.append(1)
                action()
            return st
        return mock.patch("os.stat", hooked)

    def run_swap(self, action):
        self.make({"a.txt": "a\n", "victim": "v\n", "z.txt": "z\n"})
        os.makedirs(os.path.join(self.task, "victimdir"))
        with self.swap_after_lstat("victim", action):
            commit, cap = self.capture()
        self.assertTrue(commit, cap.flags)  # the walk went on and the capture was made
        t = self.tree()
        self.assertIn("a.txt", t)
        self.assertIn("z.txt", t)
        self.assertNotIn("victim", t)
        self.assertTrue(any(f.startswith("refused (") and f.endswith(": victim") for f in cap.flags),
                        cap.flags)

    def test_file_swapped_for_symlink(self):
        v = os.path.join(self.tmp, "task", "victim")
        self.run_swap(lambda: (os.unlink(v), os.symlink("/etc/hosts", v)))

    def test_file_deleted(self):
        self.run_swap(lambda: os.unlink(os.path.join(self.tmp, "task", "victim")))

    def test_directory_deleted(self):
        self.make({"a.txt": "a\n", "d/victim": "v\n"})
        d = os.path.join(self.task, "d")
        with self.swap_after_lstat("d", lambda: shutil.rmtree(d)):
            commit, cap = self.capture()
        self.assertTrue(commit, cap.flags)
        self.assertEqual(sorted(self.tree()), ["a.txt"])
        self.assertTrue(any(f.startswith("refused (") and f.endswith(": d") for f in cap.flags), cap.flags)

    def test_name_that_is_not_utf8(self):
        self.make({"a.txt": "a\n"})
        try:
            with open(os.path.join(os.fsencode(self.task), b"bad\xffname"), "wb") as f:
                f.write(b"b\n")
        except OSError:
            self.skipTest("this filesystem refuses names that are not UTF-8")
        commit, cap = self.capture()
        self.assertTrue(commit, cap.flags)
        out = git("--git-dir", self.harness, "ls-tree", "-z", "--name-only", "refs/fusor/capture/t").stdout
        self.assertIn(b"bad\xffname", out.split(b"\0"))


class CacheSizeAndMode(Fixture):
    def test_corrupt_or_empty_cache_is_rebuilt_and_flagged(self):
        self.make({"a.txt": "a\n"})
        cache = os.path.join(self.harness, "fusor-cache.json")
        for bad in (b"", b'{"a.txt": [1, 2', b"\xff\xfe not json"):
            with self.subTest(bad=bad):
                with open(cache, "wb") as f:
                    f.write(bad)
                commit, cap = self.capture("--cache", cache)
                self.assertTrue(commit, cap.flags)
                self.assertIn("a.txt", self.tree())
                self.assertTrue(any(f.startswith("stat cache unreadable, rebuilt") for f in cap.flags),
                                cap.flags)
                with open(cache) as f:
                    self.assertIsInstance(json.load(f), dict)  # rewritten whole

    def test_cache_write_is_atomic(self):
        self.make({"a.txt": "a\n"})
        cache = os.path.join(self.harness, "fusor-cache.json")
        with open(cache, "w") as f:
            f.write("{}")
        with mock.patch.object(capture.json, "dump", side_effect=RuntimeError("disk full")):
            with self.assertRaises(RuntimeError):
                self.capture("--cache", cache)
        with open(cache) as f:
            self.assertEqual(f.read(), "{}")  # the old cache is untouched
        self.assertEqual([n for n in os.listdir(self.harness) if n.startswith("fusor-cache.json.")], [])

    def test_cache_round_trips_a_name_that_is_not_utf8(self):
        self.make({"a.txt": "a\n"})
        try:
            with open(os.path.join(os.fsencode(self.task), b"bad\xffname"), "wb") as f:
                f.write(b"b\n")
        except OSError:
            self.skipTest("this filesystem refuses names that are not UTF-8")
        old = time.time() - 10
        os.utime(os.path.join(os.fsencode(self.task), b"bad\xffname"), (old, old))
        time.sleep(1.2)  # let ctime age past the racy window
        cache = os.path.join(self.harness, "fusor-cache.json")
        for _ in range(2):
            commit, cap = self.capture("--cache", cache)
            self.assertTrue(commit, cap.flags)
            self.assertFalse([f for f in cap.flags if "cache" in f], cap.flags)
        self.assertIn("bad\udcffname", cap.new)
        self.assertIn("bad\udcffname", cap.old)  # read back from the file on the second run
    def test_racy_entries_are_not_cached(self):
        self.make({"old.txt": "o\n"})
        time.sleep(1.2)
        write(self.task, "fresh.txt", "f\n")
        cache = os.path.join(self.harness, "fusor-cache.json")
        commit, cap = self.capture("--cache", cache)
        self.assertIn("old.txt", cap.new)
        self.assertNotIn("fresh.txt", cap.new)
        self.assertIn("fresh.txt", self.tree())

    def test_per_file_cap(self):
        self.make({"tracked.bin": "small\n", "a.txt": "a\n"})
        with open(os.path.join(self.task, "huge.bin"), "wb") as f:
            f.truncate(1 << 40)  # sparse: never read
        write(self.task, "tracked.bin", b"y" * 2000)
        commit, cap = self.capture("--max-file-bytes", "1000")
        t = self.tree()
        self.assertNotIn("huge.bin", t)
        self.assertEqual(self.blob("tracked.bin"), b"small\n")
        joined = "\n".join(cap.flags)
        self.assertIn("refused, over the per-file size cap (1000 bytes): huge.bin", joined)
        self.assertIn("over the per-file size cap (1000 bytes), base version kept: tracked.bin", joined)

    def test_total_cap_refuses_the_capture(self):
        self.make({"a.txt": "a\n"})
        for i in range(5):
            write(self.task, f"f{i}", b"z" * 400)
        commit, cap = self.capture("--max-total-bytes", "1000")
        self.assertIsNone(commit)
        self.assertTrue(any(f.startswith("capture refused, over the total size cap") for f in cap.flags))
        self.assertEqual(git("--git-dir", self.harness, "rev-parse", "--verify", "-q",
                             "refs/fusor/capture/t", check=False).returncode, 1)

    def test_executable_bit_is_the_owner_bit(self):
        self.make({"a.txt": "a\n"})
        write(self.task, "owner.sh", "x\n", mode=0o744)
        write(self.task, "group.sh", "x\n", mode=0o654)
        commit, cap = self.capture()
        t = self.tree()
        self.assertEqual(t["owner.sh"][0], "100755")
        self.assertEqual(t["group.sh"][0], "100644")


if __name__ == "__main__":
    unittest.main(verbosity=2)
