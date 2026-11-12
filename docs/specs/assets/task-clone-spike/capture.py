#!/usr/bin/env python3
"""Capture a task's worktree into the harness repo without giving git the worktree.

Prototype of rule 2 for the task-clone spike. Run it with `python3 -I`.

  capture.py --harness-repo REPO.git --task DIR --base SHA --ref REF [--cache FILE]
             [--exclude-from FILE ...] [--ignore-case | --no-ignore-case]
             [--max-file-bytes N] [--max-total-bytes N]

Fusor walks the task directory itself. It opens every directory and file relative to its
parent's file descriptor with O_NOFOLLOW, so a path swapped for a symlink mid-walk is refused
rather than followed. An entry that changes type or disappears during the walk is refused and
flagged, and the walk goes on. It records symlinks as links, skips every name git would treat
as `.git` (any case, HFS-ignorable characters, NTFS short and trailing-dot forms) without
reading it, keeps a gitlink of the base tree as it was without entering that directory, and
captures any other embedded repository as plain files. It skips FIFOs, sockets and devices.

Ignore rules are git's, applied by Fusor as data: the worktree's `.gitignore` files (nested,
negation, directory-only and anchored patterns, `**`), then the harness repo's own
`info/exclude`, then any --exclude-from lists. The task's `.git/info/exclude` is never read.
A path tracked in the base tree is never ignored, as in git. A harness secret rule then
refuses any untracked file whose name looks like a secret (`.env*`, key files, credential
files), and flags a change to a tracked one.

Git sees only a fast-import stream: it runs with GIT_DIR set to the harness repo, no work
tree, no system or global config, an empty HOME, and a working directory outside the task.
Nothing in the task directory is read by git, so no config, attributes, hooks or filters from
there can run. If fast-import fails, the capture fails with a flag, and its crash report is
removed from the harness repo.

With --cache, a stat cache (device, inode, size, mtime, ctime, mode) lets unchanged files
reuse their blob id. An entry whose mtime or ctime is within one second of the capture's
start is not cached, so a rewrite in the same clock tick is read again next time. The cache
belongs with the harness repo, never in the task directory.

Prints the commit id, then one line per flagged path. A refused capture prints its flags,
writes no commit and exits 1.
"""

import argparse
import glob
import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import time

GITLINK = "160000"
RACY_NS = 1_000_000_000
# Prototype defaults. 100 MB is the largest file a common git host accepts.
MAX_FILE_BYTES = 100 * 1000 * 1000
MAX_TOTAL_BYTES = 1000 * 1000 * 1000
MAX_IGNORE_FILE_BYTES = 1 << 20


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


# ---- names git refuses ----

# Code points HFS+ ignores when it compares names (git's is_hfs_dotgit list).
HFS_IGNORABLE = dict.fromkeys(
    [0x200C, 0x200D, 0x200E, 0x200F, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E,
     0x206A, 0x206B, 0x206C, 0x206D, 0x206E, 0x206F, 0xFEFF])
NTFS_DOTGIT = re.compile(r"(?:\.git|git~1)[. ]*(?::.*)?", re.I | re.S)
NTFS_DOTGITMODULES = re.compile(r"(?:\.gitmodules|gitmod~\d+|gi7eba~\d+)[. ]*(?::.*)?", re.I | re.S)


def unsafe_name(name, is_link=False):
    """True for a name git's verify_path refuses with core.protectHFS and core.protectNTFS on.

    A superset: case is folded and HFS-ignorable code points are dropped for every name, and
    the NTFS forms apply everywhere, so a name unsafe on any platform is refused on all."""
    s = name.decode("utf-8", "surrogateescape")
    folded = s.translate(HFS_IGNORABLE).casefold()
    if folded == ".git" or NTFS_DOTGIT.fullmatch(s):
        return True
    if is_link and (folded == ".gitmodules" or NTFS_DOTGITMODULES.fullmatch(s)):
        return True
    return False


# ---- git ignore rules, applied as data ----

POSIX_CLASSES = {
    "alnum": "a-zA-Z0-9", "alpha": "a-zA-Z", "blank": " \\t", "cntrl": "\\x00-\\x1f\\x7f",
    "digit": "0-9", "graph": "!-~", "lower": "a-z", "print": " -~", "punct": "!-/:-@\\[-`{-~",
    "space": " \\t\\n\\r\\f\\v", "upper": "A-Z", "xdigit": "0-9a-fA-F",
}


def _bracket(pat, i):
    """Translate the bracket expression at pat[i] == '['. Returns (regex, next index) or None."""
    n, j = len(pat), i + 1
    neg = j < n and pat[j] in "!^"
    j += neg
    items, first = [], True
    while j < n and (pat[j] != "]" or first):
        first = False
        if pat.startswith("[:", j):
            k = pat.find(":]", j + 2)
            if k != -1 and pat[j + 2:k] in POSIX_CLASSES:
                items.append(POSIX_CLASSES[pat[j + 2:k]])
                j = k + 2
                continue
        if pat[j] == "\\" and j + 1 < n:
            lo, j = pat[j + 1], j + 2
        else:
            lo, j = pat[j], j + 1
        if j + 1 < n and pat[j] == "-" and pat[j + 1] != "]":
            hi, j = pat[j + 1], j + 2
            if hi == "\\" and j < n:
                hi, j = pat[j], j + 1
            # git's wildmatch matches a range's first character on its own before it tries
            # the range, so an inverted range such as z-a matches only z.
            items.append(re.escape(lo) + "-" + re.escape(hi) if lo <= hi else re.escape(lo))
        else:
            items.append(re.escape(lo))
    if j >= n:
        return None  # unterminated: wildmatch matches nothing
    body = "".join(items)
    if not body:
        return ("[^/]" if neg else "(?!)"), j + 1
    # A bracket expression never matches '/' when matching paths.
    return ("[^/" + body + "]" if neg else "(?!/)[" + body + "]"), j + 1


def wildmatch_regex(pat):
    """git's wildmatch with WM_PATHNAME, as a regex source, or None if it can never match."""
    out, i, n = [], 0, len(pat)
    while i < n:
        c = pat[i]
        if c == "\\" and i + 1 < n:
            out.append(re.escape(pat[i + 1]))
            i += 2
        elif c == "*":
            j = i
            while j < n and pat[j] == "*":
                j += 1
            if j - i >= 2 and (i == 0 or pat[i - 1] == "/") and (j == n or pat[j] == "/"):
                if j == n:
                    out.append(".*")
                else:
                    out.append("(?:.*/)?")
                    j += 1
            else:
                out.append("[^/]*")
            i = j
        elif c == "?":
            out.append("[^/]")
            i += 1
        elif c == "[":
            got = _bracket(pat, i)
            if got is None:
                return None
            out.append(got[0])
            i = got[1]
        else:
            out.append(re.escape(c))
            i += 1
    return "".join(out)


def _trim_trailing_spaces(line):
    """git's trim_trailing_spaces: drop trailing spaces unless the first is escaped."""
    last_space, i = None, 0
    while i < len(line):
        if line[i] == " ":
            if last_space is None:
                last_space = i
        elif line[i] == "\\":
            i += 1
            if i >= len(line):
                return line
            last_space = None
        else:
            last_space = None
        i += 1
    return line if last_space is None else line[:last_space]


class Pattern:
    __slots__ = ("negated", "dir_only", "basename_only", "rx")

    def __init__(self, negated, dir_only, basename_only, rx):
        self.negated, self.dir_only, self.basename_only, self.rx = negated, dir_only, basename_only, rx


def parse_ignore(data, icase):
    """Parse a gitignore file's bytes into patterns, in file order."""
    pats = []
    for raw in data.split(b"\n"):
        line = _trim_trailing_spaces(raw.decode("utf-8", "surrogateescape"))
        if not line or line.startswith("#"):
            continue
        negated = line.startswith("!")
        if negated:
            line = line[1:]
        dir_only = line.endswith("/")
        if dir_only:
            line = line[:-1]
        basename_only = "/" not in line
        if line.startswith("/"):
            line = line[1:]
        src = wildmatch_regex(line)
        if not line or src is None:
            continue
        flags = re.S | (re.I if icase else 0)
        pats.append(Pattern(negated, dir_only, basename_only, re.compile(src, flags)))
    return pats


class IgnoreStack:
    """The pattern lists in effect at one point of the walk. The deepest .gitignore ranks
    first; the harness's own lists rank below every .gitignore, in the order given, as git
    ranks info/exclude and then core.excludesFile."""

    def __init__(self, harness_lists):
        self.dirs = []  # (directory prefix as str, patterns), outermost first
        self.harness = harness_lists

    def ignored(self, path, is_dir):
        s = path.decode("utf-8", "surrogateescape")
        name = s.rsplit("/", 1)[-1]
        groups = list(reversed(self.dirs)) + [("", p) for p in self.harness]
        for prefix, pats in groups:
            rel = s[len(prefix):]
            for p in reversed(pats):  # the last matching line in a file wins
                if p.dir_only and not is_dir:
                    continue
                if p.rx.fullmatch(name if p.basename_only else rel):
                    return not p.negated
        return False


# ---- the harness secret rule ----

SECRET_NAMES = re.compile(
    r"\.env|\.env\..*|\.envrc|.*\.(?:pem|key|p12|pfx|jks|keystore|ppk|tfvars)"
    r"|id_(?:rsa|dsa|ecdsa|ed25519)(?:(?!\.pub$).)*"
    r"|\.netrc|\.npmrc|\.pypirc|\.git-credentials|credentials(?:\.json)?",
    re.I | re.S)
SECRET_DIRS = re.compile(r"\.ssh|\.gnupg|\.aws|\.docker", re.I)


def secret_like(path):
    parts = path.decode("utf-8", "surrogateescape").split("/")
    return bool(SECRET_NAMES.fullmatch(parts[-1])) or any(SECRET_DIRS.fullmatch(p) for p in parts[:-1])


# ---- the walk ----

def quote(path):
    """fast-import path syntax: C-style quoting when needed. Paths are bytes."""
    if any(c in path for c in b'\n"\\') or path.startswith(b" "):
        return b'"' + path.replace(b"\\", b"\\\\").replace(b'"', b'\\"').replace(b"\n", b"\\n") + b'"'
    return path


def blob_id(data):
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


class Refused(Exception):
    """The whole capture is refused."""


class Capture:
    def __init__(self, base_entries, cache, harness_lists=(), icase=False,
                 max_file=MAX_FILE_BYTES, max_total=MAX_TOTAL_BYTES, start_ns=None):
        self.base = base_entries  # path bytes -> (mode, sha), every entry of the base tree
        self.base_dirs = {p[:i] for p in base_entries for i in range(len(p)) if p[i:i + 1] == b"/"}
        self.old = cache
        self.new = {}
        self.cmds = []  # bytes chunks of the fast-import stream, file commands only
        self.flags = []
        self.ignore = IgnoreStack(list(harness_lists))
        self.icase = icase
        self.max_file, self.max_total, self.read_total = max_file, max_total, 0
        self.start_ns = time.time_ns() if start_ns is None else start_ns

    def flag(self, text, path):
        self.flags.append(f"{text}: {path.decode('utf-8', 'backslashreplace')}")

    def load_ignore(self, dfd, prefix):
        """Read the directory's .gitignore as data. Like git, never through a symlink."""
        try:
            fd = os.open(".gitignore", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
        except FileNotFoundError:
            return None
        except OSError as e:
            self.flag(f"ignore rules not read ({e.strerror})", prefix + b".gitignore")
            return None
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                self.flag("ignore rules not read (not a regular file)", prefix + b".gitignore")
                return None
            data = os.read(fd, MAX_IGNORE_FILE_BYTES + 1)
            if len(data) > MAX_IGNORE_FILE_BYTES:
                self.flag("ignore rules not read (too large)", prefix + b".gitignore")
                return None
            return parse_ignore(data, self.icase)
        finally:
            os.close(fd)

    def walk(self, dfd, prefix, in_ignored=False):
        """Walk the directory open at dfd. Inside an ignored directory only paths tracked in
        the base are captured, as in git."""
        pushed = False
        if not in_ignored:
            pats = self.load_ignore(dfd, prefix)
            if pats:
                self.ignore.dirs.append((prefix.decode("utf-8", "surrogateescape"), pats))
                pushed = True
        try:
            for name in sorted(os.listdir(dfd)):
                bname = os.fsencode(name)
                path = prefix + bname
                if unsafe_name(bname):
                    if bname != b".git":  # the task's own .git is expected; a variant is not
                        self.flag("skipped, a name git treats as .git", path)
                    continue  # never read, never entered
                try:
                    self.entry(dfd, name, path, in_ignored)
                except OSError as e:
                    self.flag(f"refused ({e.strerror})", path)
        finally:
            if pushed:
                self.ignore.dirs.pop()

    def entry(self, dfd, name, path, in_ignored):
        st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
        is_dir = stat.S_ISDIR(st.st_mode)
        tracked = path in self.base or (is_dir and path in self.base_dirs)
        if not tracked and (in_ignored or self.ignore.ignored(path, is_dir)):
            return
        if is_dir:
            if path in self.base and self.base[path][0] == GITLINK:
                self.add_gitlink(path, dfd, name)
                return
            ignored_dir = in_ignored or self.ignore.ignored(path, True)
            sub = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=dfd)
            try:
                if any(unsafe_name(os.fsencode(n)) for n in os.listdir(sub)):
                    self.flag("embedded repo captured as plain files", path)
                self.walk(sub, path + b"/", ignored_dir)
            finally:
                os.close(sub)
            return
        is_link = stat.S_ISLNK(st.st_mode)
        if is_link and unsafe_name(os.fsencode(name), is_link=True):
            self.flag("skipped, a symlink name git refuses", path)
            return
        if not is_link and not stat.S_ISREG(st.st_mode):
            self.flag("skipped, not a file, directory or symlink", path)
            return
        secret = secret_like(path)
        if secret and path not in self.base:
            self.flag("refused, a secret-like name (harness rule)", path)
            return
        if is_link:
            self.emit(b"120000", path, os.fsencode(os.readlink(name, dir_fd=dfd)), None)
            return
        mode = b"100755" if st.st_mode & stat.S_IXUSR else b"100644"  # git uses the owner bit
        key = [st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns, st.st_mode]
        ckey = path.decode("utf-8", "surrogateescape")
        hit = self.old.get(ckey)
        if hit and hit[:-1] == key:
            self.cmds.append(b"M %s %s %s\n" % (mode, hit[-1].encode(), quote(path)))
            self.new[ckey] = hit
            self.flag_tracked_secret(secret, path, hit[-1])
            return
        if st.st_size > self.max_file:
            self.over_cap(path)
            return
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                self.flag("refused, changed type during capture", path)
                return
            chunks, size = [], 0
            while size <= self.max_file:  # bounded even if the file grows after the stat
                chunk = os.read(fd, min(1 << 20, self.max_file + 1 - size))
                if not chunk:
                    break
                chunks.append(chunk)
                size += len(chunk)
        finally:
            os.close(fd)
        if size > self.max_file:
            self.over_cap(path)
            return
        self.read_total += size
        if self.read_total > self.max_total:
            self.flag(f"capture refused, over the total size cap ({self.max_total} bytes) at", path)
            raise Refused()
        data = b"".join(chunks)
        racy = max(st.st_mtime_ns, st.st_ctime_ns) >= self.start_ns - RACY_NS
        self.emit(mode, path, data, None if racy else key, ckey)
        self.flag_tracked_secret(secret, path, blob_id(data))

    def flag_tracked_secret(self, secret, path, sha):
        if secret and self.base[path][1] != sha:
            self.flag("changed, a tracked file with a secret-like name", path)

    def over_cap(self, path):
        if path in self.base:
            mode, sha = self.base[path]
            self.cmds.append(b"M %s %s %s\n" % (mode.encode(), sha.encode(), quote(path)))
            self.flag(f"over the per-file size cap ({self.max_file} bytes), base version kept", path)
        else:
            self.flag(f"refused, over the per-file size cap ({self.max_file} bytes)", path)

    def add_gitlink(self, path, dfd, name):
        # The base's gitlink stays as it was; the directory is not entered and nothing in it
        # is captured or run.
        self.cmds.append(b"M %s %s %s\n" % (GITLINK.encode(), self.base[path][1].encode(), quote(path)))
        try:
            sub = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=dfd)
        except OSError:
            return
        try:
            if os.listdir(sub):
                self.flag("submodule contents not captured", path)
        finally:
            os.close(sub)

    def emit(self, mode, path, data, key, ckey=None):
        self.cmds.append(b"M %s inline %s\ndata %d\n" % (mode, quote(path), len(data)))
        self.cmds.append(data + b"\n")
        if key is not None:
            self.new[ckey] = key + [blob_id(data)]


def read_lists(paths, icase):
    lists = []
    for p in paths:
        if os.path.isfile(p):
            with open(p, "rb") as f:
                lists.append(parse_ignore(f.read(), icase))
    return lists


def write_cache(path, data):
    """Replace the cache whole: write a temporary file beside it, then rename it over it.
    Keys hold non-UTF-8 names as lone surrogates, which json writes as \\u escapes."""
    fd, tmp = tempfile.mkstemp(prefix=os.path.basename(path) + ".", dir=os.path.dirname(path) or ".")
    try:
        with os.fdopen(fd, "w", encoding="ascii") as f:
            json.dump(data, f)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise


def run(a):
    """Returns (commit or None, Capture)."""
    repo = os.path.realpath(a.harness_repo)
    icase = (sys.platform == "darwin") if a.ignore_case is None else a.ignore_case
    with tempfile.TemporaryDirectory() as empty:
        base = harness_git(repo, empty, "rev-parse", "--verify", a.base + "^{commit}").decode().strip()
        entries = {}
        for entry in harness_git(repo, empty, "ls-tree", "-r", "-z", base).split(b"\0"):
            if entry:
                meta, path = entry.split(b"\t", 1)
                mode, _, sha = meta.decode().split()
                entries[path] = (mode, sha)
        cache, cache_flag = {}, None
        if a.cache and os.path.exists(a.cache):
            try:
                with open(a.cache, encoding="utf-8") as f:
                    cache = json.load(f)
                if not isinstance(cache, dict):
                    raise ValueError("not an object")
            except (OSError, ValueError) as e:  # ValueError covers bad JSON and bad UTF-8
                cache, cache_flag = {}, f"stat cache unreadable, rebuilt ({type(e).__name__}): "
        # The harness repo's own info/exclude, then the harness's other lists; never the task's.
        lists = read_lists([os.path.join(repo, "info", "exclude")] + a.exclude_from, icase)
        cap = Capture(entries, cache, lists, icase, a.max_file_bytes, a.max_total_bytes)
        if cache_flag:
            cap.flags.append(cache_flag + a.cache)
        root = os.open(a.task, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            cap.walk(root, b"")
        except Refused:
            return None, cap
        finally:
            os.close(root)
        msg = b"fusor capture"
        head = (f"commit {a.ref}\nmark :1\n"
                f"committer Fusor <fusor@example.invalid> {int(time.time())} +0000\n"
                f"data {len(msg)}\n").encode() + msg + f"\nfrom {base}\ndeleteall\n".encode()
        try:
            # Refuse every platform's unsafe names, whatever this platform's defaults are.
            harness_git(repo, empty, "-c", "core.protectHFS=true", "-c", "core.protectNTFS=true",
                        "fast-import", "--quiet", "--force",
                        data=head + b"".join(cap.cmds) + b"\n")
        except subprocess.CalledProcessError as e:
            for crash in glob.glob(os.path.join(glob.escape(repo), "fast_import_crash_*")):
                os.remove(crash)
            err = e.stderr.decode("utf-8", "backslashreplace").strip().splitlines()
            cap.flags.append("capture failed in fast-import: " + (err[0] if err else "no message"))
            return None, cap
        commit = harness_git(repo, empty, "rev-parse", a.ref).decode().strip()
    if a.cache:
        write_cache(a.cache, cap.new)
    return commit, cap


def parse_args(argv=None):
    p = argparse.ArgumentParser()
    p.add_argument("--harness-repo", required=True)
    p.add_argument("--task", required=True)
    p.add_argument("--base", required=True)
    p.add_argument("--ref", required=True)
    p.add_argument("--cache")
    p.add_argument("--exclude-from", action="append", default=[])
    p.add_argument("--ignore-case", dest="ignore_case", action="store_true", default=None)
    p.add_argument("--no-ignore-case", dest="ignore_case", action="store_false")
    p.add_argument("--max-file-bytes", type=int, default=MAX_FILE_BYTES)
    p.add_argument("--max-total-bytes", type=int, default=MAX_TOTAL_BYTES)
    return p.parse_args(argv)


def main():
    commit, cap = run(parse_args())
    if commit:
        print(commit)
    for line in cap.flags:
        print("flag:", line)
    return 0 if commit else 1


if __name__ == "__main__":
    sys.exit(main())
