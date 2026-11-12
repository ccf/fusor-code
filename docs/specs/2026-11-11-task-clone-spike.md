# Task-clone spike: per-task clones and setup snapshots

Decision record for M0 Task 17. ADR-002 runs every task in its own git clone, so the agent never works in the user's repo. The question: how should the harness make those clones and the setup snapshots that sit under them, cheaply and safely, on each filesystem?

## Decision

1. **Harness repo.** The harness keeps one bare repo per user repo at `~/.fusor/repos/<hash>.git`. It creates it once with `git clone --bare --local --no-hardlinks` (a byte copy of the object files, sharing no inode with the user's repo) and keeps it current with `git fetch` from the user's repo. Creation took 8.4 s for the full Linux history (5.7 GB) on APFS; a fetch takes 0.01 to 1.2 s.
2. **Task clone.** The harness first pins the task's base in the harness repo (`refs/fusor/base/<task>`). It then builds the task clone by hand rather than with `git clone`. That way the clone holds no copied refs, and shallow user repos take the same path:

   ```
   git init --template= <task dir>
   echo <harness repo>/objects > <task dir>/.git/objects/info/alternates
   cp <harness repo>/shallow <task dir>/.git/shallow     # only if the harness repo is shallow
   git -C <task dir> update-ref refs/heads/task <base sha>
   git -C <task dir> symbolic-ref HEAD refs/heads/task
   git -C <task dir> checkout -f task                   # or a snapshot copy instead
   ```

   The clone borrows objects through alternates and owns none of the harness repo's files. Its only ref is `refs/heads/task`, at the pinned base. In the test it passed `fsck` fresh, and again after a user history rewrite, a tag deletion and a harness gc (`attacks.sh`, "M1 task clone"). The `git clone --shared` it replaces costs 0.01 to 0.04 s plus the checkout. The hand-built clone does the same work without the ref copy: it writes no objects. Its time on the kernel was not measured. Its `.git` holds about 10 MB for the kernel, mostly the index (see the note under Task clones for the APFS figure).

   Copied refs are why the earlier command, `git clone --shared --no-checkout --no-tags --single-branch` and then `git remote remove origin`, was dropped. Its local branch sat on the harness repo's unpinned tip. On git 2.54 and 2.43 it also failed `fsck` before any gc; the reviewer traced this on 2.54 to a dangling `origin/HEAD`. Every borrower pins its base in the harness repo for as long as it lives: a task as `refs/fusor/base/<task>`, a template as `refs/fusor/template/<template>`. A template is evicted before its pin is dropped. The harness repo never runs gc on its own (`gc.auto 0`); the harness runs gc only with all pins in place.
   The hand-built path matters most for shallow user repos, because git silently ignores `--shared` for a shallow source (see Task clones).
3. **Rejected:** `--local` with hardlinks shares inodes, and an in-place write through the task clone corrupted the repo it came from (shown below). `--no-local` took 3.5 minutes per kernel clone on the Mac and 7 minutes in the Linux VM, so it stays in the eval runner only, where the history strip needs it.
4. **Setup snapshots.** The harness prepares one template per base commit and setup (a task clone with `node_modules`, `target` or similar in place) and gives each task a copy of it:

   | Filesystem | Method | Kernel tree copy | Space used |
   |---|---|---|---|
   | APFS (macOS) | `clonefile(2)` on the whole directory, one call | 0.94 s | ~35 MB of metadata |
   | Btrfs | `btrfs subvolume snapshot` when the template is a subvolume, else `cp -a --reflink=always` | 0.004 s / 2.3 s | none visible |
   | XFS (reflink=1) | `cp -a --reflink=always` | 1.8 s | 64 MB |
   | ext4 and anything else | **fallback:** `cp -a` of the whole template | 2.5 s | full size, 1.95 GB |

   The harness probes the filesystem once per harness repo: it tries a clone or reflink of a small file in the template's directory and falls back to the plain path on `ENOTSUP`, `EXDEV` or a failed `--reflink=always`. Hardlinked copies (`cp -al`) are never a fallback, for the same reason as `--local`.
5. **Index settings.** Every copy changes inode numbers, so git re-reads and re-hashes every tracked file on the first `git status`. The template's config sets `core.checkStat=minimal` and `core.trustctime=false` before its setup command runs (rule 5), which cut the kernel's first status after a copy from 14.8 s to 0.94 s on APFS and from 8.7 s to 0.06 s on XFS (single runs). The cost is a blind spot: a same-size rewrite that also restores the mtime is invisible to the task's own `git status`. The harness's capture of the result does not rely on the task's index (rule 2 below).

The three ADR-002 attacks (a `post-merge` hook, `core.fsmonitor`, `git stash clear`) reached the user's repo from a linked worktree. From a task clone they did not reach it, on both git versions tested. What a task clone protects is the user's git state: config, hooks directory, refs and stash. It does not protect the user from the content of the result. **The sandbox is off by default** (`docs/specs/2026-11-11-sandbox-spike.md`). Without it, the task clone guards against accidents, not against a hostile agent, which can write to the user's `.git` by path.

M1 must also follow these rules, each tested below:

1. **Deny writes in the sandbox.** "No remote" does not stop a push by path. The sandbox must deny writes to these places:
   - the user's repo;
   - `~/.fusor/repos`, which also holds each task's capture stat cache inside the harness repo (`attacks.sh` keeps it at the repo's top level; M1 can put it under `fusor/`);
   - the template directory.

   Template setup runs under the same sandbox as a task.
2. **Git is never given the task's worktree; Fusor walks it.** Any git command with the task as its work tree can load config from inside it. With the harness repo as `--git-dir`, `git add -A` still runs `git status` inside every embedded repo it meets, and that loads the embedded repo's own config and attributes. A `-c` override list cannot be complete, because filter, diff and merge drivers are named by the agent. So the capture is a Fusor-side walk, prototyped in `capture.py`:
   - Fusor opens each directory and file relative to its parent's descriptor with `O_NOFOLLOW`, so a path swapped for a symlink during the walk is refused, not followed. A regular file is opened non-blocking and re-checked with `fstat`.
   - Symlinks are recorded as links (mode 120000, target as data). Executable bits are kept. FIFOs, sockets and devices are skipped and flagged.
   - Every entry named `.git` is skipped, at any depth, and never read.
   - A path that is a gitlink in the base tree keeps the base's gitlink. Fusor does not enter that directory, and flags it if it now holds anything. Any other directory holding a `.git` is captured as plain files, without its `.git`, and flagged.
   - Git sees only a `git fast-import` stream. It runs with `GIT_DIR` set to the harness repo and no work tree, with `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null` and an empty `HOME`, from a working directory outside the task. The result is a commit on `refs/fusor/capture/<task>` whose parent is the base.
   - An optional stat cache (device, inode, size, mtime, ctime and mode per path) lets unchanged files reuse their blob id. An agent cannot restore a ctime, so a rewrite always reads as a change. The cache lives under the harness repo (rule 1).

   This was tested against the reviewer's two cases. The first was an embedded repo with a planted filter, using a persistent index; there the round-2 capture ran the filter on its second capture. The second was an agent-made repo at a base submodule's path, using a fresh index; there the round-2 capture ran the filter on its first capture. It was also tested against the `commondir` redirect, a planted `info/attributes` filter, a planted fsmonitor, a worktree `.gitattributes` naming a filter and a symlink pointing out of the tree. Nothing ran, on git 2.54 and 2.43. The user's `HEAD` stayed put, no `.git` path was captured, the symlink was stored as a link, and the agent's change was captured.
   **Cost** (100,000 files of 4 KB, APFS, single runs, `capture-cost.sh`):
   - the Python walk with no cache: 9.6 s;
   - with the stat cache: 19.2 s for the first capture, which fills the cache and hashes every file in Python, then 1.3 to 1.4 s;
   - the round-2 git captures in the same run: 9.8 to 11.9 s with a fresh index, then 0.3 to 0.4 s with a persistent one.

   M1's Rust walk should land near git's figures. That is an estimate, not a measurement.
   Submodule changes are not captured. M1 must report them as a limitation, or capture them with the same walk under the submodule's own harness repo.
3. **The harness never runs git with the task's git dir.** The agent controls everything under `<task>/.git`. It can replace it with a gitfile, or with a real directory whose `commondir` file points at the user's repo. Symlinked `objects/` or `refs/` would work too. So an `lstat` check that `.git` is a real directory is only a sanity check, not a trust boundary: the `commondir` case passed it. Pointing git at the task's own `.git` explicitly (`--git-dir=<task>/.git`) is not a fix either. git still follows `commondir`, and in the test that commit moved the user's `HEAD`. M1 therefore never names the task's `.git` in any harness git command, under any flag. The harness runs no git on a task at all. Rule 2's capture reads the task with Fusor's own walk and gives git only a stream. In the test, that capture stayed clean against the `commondir` redirect, and it never captured a `.git` path.
   Committed history in the task clone is not read unsandboxed. A fetch from the clone runs upload-pack, which loads the clone's config, so rule 2 forbids it. M1 either captures the result as a tree only, or runs the fetch's upload-pack inside the task sandbox and treats everything it returns as untrusted. The harness also never fetches into or pushes into a task clone, because both run the clone's `core.alternateRefsCommand`.
4. **Programs carried in the tree are flagged.** The harness looks up every command-valued git setting in effect for the user's repo, from system, global and repo config. Where that setting's program path resolves inside the worktree, a change to that path in a result is flagged. The settings include:
   - `core.hooksPath`, including a relative global one, which git resolves against the worktree;
   - `core.fsmonitor`;
   - `filter.*.clean` and `filter.*.smudge`;
   - `diff.*.textconv` and `diff.external`;
   - `merge.*.driver`.

   Known hook managers are flagged too: `.husky/`, `lefthook.yml` and `.pre-commit-config.yaml`. Only the `core.hooksPath` case was tested.
5. **All harness git on a template happens before its setup command runs.** That covers `init`, the alternates line, the ref, the checkout and the index settings. The setup command (for example `npm ci` with scripts) is repo code, and it can write the template's `.git`. After it runs, the template's git dir is untrusted like a task's, and so is every copy's. The prototype broke this rule: `measure.py` runs `git status` in the template after copying in the setup output. That is harmless there, because nothing ran setup, but it must not be carried into M1. The result is delivered for review without a checkout in the user's worktree: as a diff, or checked out in a harness-owned directory with hooks off.

## Method

**Machine.** Apple M4 Max, 16 cores, 64 GB, internal SSD, macOS 27.0.1, APFS (case-insensitive, the default). Linux numbers come from Docker Desktop's VM on the same Mac: kernel 7.0.14-linuxkit, 16 vCPU, 54 GB, Ubuntu 24.04 userland, GNU coreutils 9.4. Each Linux filesystem was a fresh 48 GB sparse image, loop-mounted inside a throwaway privileged container. The stand-in user repos were copied onto it untimed before measuring. All timings come from one machine and are relative, not a benchmark. The Linux images sit on the VM's disk with a large page cache, so Linux copy times are warm-cache figures.

**git.** Apple Git 2.54.0 on the Mac; git 2.43.0 in the containers. Every measured git command ran the way the harness will: no system or global config, `core.hooksPath=/dev/null`, `core.fsmonitor=false`.

**Repos** (the stand-in "user repos"):

| Repo | Commit | Tracked files | History | Setup output |
|---|---|---|---|---|
| Linux kernel (`torvalds/linux`) | `067c5c24` (2026-11-10) | 97,362 | full, 1,506,282 commits, 5.7 GB of packs | none |
| `rust-lang/cargo` | `ede6cefe` (2026-11-11) | 3,090 | full, 23,723 commits, 87 MB | none, clone timing only |
| Fusor | `e8103288` (main at the spike) | 153 | 116 commits, 1.2 MB | `target/` from a debug build, 4.3 GB, 33,793 entries |
| `axios/axios` | `4ee8d46f` (2026-11-11) | 532 | full, 2,281 commits, 30 MB | `node_modules/` from `npm ci`, 199 MB, 16,977 entries |

The kernel was first cloned shallow, but git ignores `--local` and `--shared` for a shallow source, so I fetched the full history. What that means for shallow user repos is under Task clones. `npm ci` ran with `--ignore-scripts` (7.3 s, warm npm cache), and no dependency code ran on the host. I did not build cargo on the host, for the same reason. The Rust setup snapshot instead uses a real `target/` from a debug build of a Fusor worktree on this machine. I copied it in rather than building it during the spike. Cargo is measured for clones only.

**What "space" means.** On Linux, space is the drop in free space after a sync, on an otherwise idle loop filesystem. On the Mac, free space moved by up to 1 GB at idle, because other work shares the disk. Mac git-dir sizes therefore come from `du` with the harness repo counted once, which counts a hardlinked file once. Mac snapshot space is the free-space drop, and it is only meaningful well above 100 MB. Btrfs reports no free-space drop for reflinks and snapshots, because it allocates metadata in large chunks.

**Scripts** are in `docs/specs/assets/task-clone-spike/`:

- `measure.py` takes the clone and snapshot measurements and prints JSON lines;
- `clonefile-dir.c` makes the one-call directory clone on macOS;
- `linux-run.sh` is the container side;
- `bare-modes.sh` times harness-repo creation by copy and by hardlink (`results/mac-bare-modes.jsonl`). It is a reconstruction written after the run; the original loop ran plain git, without the harness's config isolation;
- `capture.py` is the prototype of rule 2's Fusor-side capture;
- `capture-cost.sh` times the capture three ways (`results/mac-capture-cost.txt`): the round-2 git captures with a fresh and with a persistent index, and the Fusor-side walk;
- `attacks.sh` runs the attacks;
- `summarize.py` prints medians.

The raw results are in `results/` there. Every figure below is the median of three runs unless it says n=1. Single runs: all of the harness-repo table, the feed times and every "minimal stat" first-status figure.

## Harness repo: creating and feeding it

All figures in this table are single runs (n=1).

| Repo | `--no-local` (re-pack) | `--local --no-hardlinks` (copy) | `--local` (hardlinks) | Feed: one new commit |
|---|---|---|---|---|
| Linux, APFS | 224.7 s | 8.4 s | 0.12 s | 1.24 s |
| Linux, ext4 | not run | 6.6 s | not run | 0.24 s |
| cargo, APFS | 2.7 s | 0.20 s | 0.11 s | 0.07 s |
| axios, APFS | 0.62 s | 0.15 s | 0.11 s | 0.05 s |

The copy is the choice. It is 27 times faster than re-packing the kernel, and it shares no inode with the user's repo. A hardlinked harness repo would cost nothing, but then a write through any hardlinked path would reach the user's objects. Nothing in the chosen design writes there, but a copy removes the question for 8 s once per repo. The copy keeps the user's packs as they are, so it is 6.06 GB against 5.6 GB re-packed. `clone --bare` copies neither the user's hooks nor their config.

An option for M1, not measured as a whole: on APFS and reflink filesystems, the harness could build the harness repo by `git init --bare`, a clone or reflink copy of `objects/`, and a fetch of the refs. That would make the 5.7 GB copy nearly free in space.

## Task clones

Time is clone (no checkout) plus checkout; git dir is the space the clone's `.git` adds beyond the harness repo. The Mac task clones were taken from a harness repo made with `--no-local` (one re-packed pack). The ext4 ones were taken from the chosen copy (the user's six packs as they were). Neither `--shared` nor `--local` copies objects, so the difference shows up at most in checkout time.

| Repo | Method | APFS time | ext4 time | Git dir |
|---|---|---|---|---|
| Linux | `--shared` | 0.04 + 11.2 s | 0.01 + 3.9 s | 10.7 MB (ext4); 101 MB recorded on APFS, see below |
| Linux | `--local` hardlinks | 0.04 + 9.7 s | 0.01 + 4.4 s | 10.7 MB (ext4); 101 to 112 MB recorded on APFS; objects shared by inode |
| Linux | `--local --no-hardlinks` | 5.3 + 9.8 s | 8.6 + 5.4 s | 5.7 GB (APFS) / 6.06 GB (ext4) |
| Linux | `--no-local` | 197.5 + 10.3 s | 422.5 + 4.7 s | 5.6 GB |
| cargo | `--shared` | 0.03 + 0.32 s | 0.01 + 0.12 s | 0.5 MB |
| cargo | `--no-local` | 2.3 + 0.33 s | 2.9 + 0.11 s | 85 to 91 MB |
| axios | `--shared` | 0.03 + 0.07 s | 0.01 + 0.03 s | 0.2 MB |
| axios | `--no-local` | 0.48 + 0.06 s | 0.62 + 0.03 s | 31 MB |
| Fusor | `--shared` | 0.03 + 0.03 s | 0.01 + 0.01 s | 0.1 MB |
| Fusor | `--no-local` | 0.07 + 0.03 s | 0.06 + 0.01 s | 1.2 MB |

**The APFS git-dir figure.** The script measures the harness repo once, then subtracts that figure from a joint `du` of the harness repo and the clone's `.git`. On ext4 this gives 10.7 MB, the size of the index. On APFS it recorded 101 MB. In a manual check during the run, a fresh `--shared` kernel clone's `.git` held a 10.5 MB index and little else. The joint `du` minus the harness repo's size *at that moment* gave 10.5 MB. By then the harness repo measured about 75 MB more than its size at creation, which most likely means APFS had not yet counted all the blocks of the just-written 5.1 GB pack. I take 10.5 MB as the real figure. The check was manual, it is not in `results/`, and the scratch is gone, so it cannot be re-run from the committed files.

A kernel checkout adds 1.95 GB on both systems. `--shared` and hardlinked `--local` cost the same, so safety decides between them, and `--shared` wins (see Attacks).

On case-insensitive APFS, 26 kernel paths collide in 13 pairs, and every kernel checkout shows 13 modified files at once. The cause is the default filesystem, not the clone method. M1 should report it as a repo problem rather than as the agent's change.

**Rules `--shared` brings, all tested:**

- **Pin every borrower's base.** A task clone borrows objects it does not own. If the user rewrites history, the next feed and gc in the harness repo can prune the task's base commit. In the hazard test, an unpinned task clone was broken after a harness gc, and a clone whose base was pinned under `refs/fusor/base/` stayed clean. Templates are borrowers too, and they live longer than any task. Every snapshot copy carries the template's alternates. The harness drops a task's pin when the task's clone is deleted, and a template's pin only after the template is evicted.
- **No copied refs.** A default `--shared` clone copies every tag into `refs/tags/`, and `git remote remove origin` leaves them. In the test, a template whose base was pinned still failed `fsck` after the user deleted a tag and the harness ran gc, and so did its copy. With `--no-tags --single-branch --branch <pinned branch>`, both stayed clean. The hand-built clone in Decision item 2 copies no refs at all, so templates are built the same way.
- **The sandbox must allow reads** of the harness repo's `objects/` directory, which lies outside the task directory, and must deny writes to it.
- **A shallow user repo silently defeats `--shared`.** Creating the harness repo from a depth-1 user repo printed `source repository is shallow, ignoring --local`, and the harness repo came out shallow. A `--shared` clone from it then printed nothing, wrote no `objects/info/alternates` and copied every object. That is the `--no-local` cost: 3.5 to 7 minutes per kernel-sized task. A hand-built borrower worked, with zero objects of its own and a clean `fsck` and `status`. It was made with `git init`, an `objects/info/alternates` line pointing at the harness repo, a copy of the harness repo's `shallow` file, a ref at the base and a checkout. Decision item 2 now builds every task clone this way. M1 still checks `git rev-parse --is-shallow-repository` on the user repo, to know whether to copy the `shallow` file. Partial-clone user repos (`--filter`) were not tested; M1 should give them the same check, and warn or refuse until they are tested.
- **A task can read every object in the harness repo** by hash, including results that other tasks have fetched in. All of it is the same user's code, so I rate this low, but M1 should know it.
- **The eval runner keeps `--no-local`.** It strips history so the fix cannot be found, and pruning cannot remove objects that another repo holds. That is why it refuses alternates (`crates/fusor-eval/src/swebench.rs`). M1 tasks do not strip history, so `--shared` is safe for them. Its cost is in the table above: 3.5 to 7 minutes per kernel clone, against 0.04 s.

## Setup snapshots

Copy time is for the whole template: the task clone's `.git`, the checkout and the setup output. "First status" is the first `git status` in the copy, run with the harness's flags.

| Template | Filesystem | Method | Copy | Space | First status (default / minimal stat) |
|---|---|---|---|---|---|
| Linux (103,724 entries, 1.9 GB) | APFS | `clonefile` on the directory | 0.94 s | 35 MB | 14.8 s / 0.94 s |
| | APFS | `cp -c` (a clone per file) | 11.9 s | 34 MB | 14.8 s |
| | APFS | `cp -R` plain | 39.9 s | 1.97 GB | 16.0 s |
| | Btrfs | subvolume snapshot | 0.004 s | none visible | 0.36 s |
| | Btrfs | `cp --reflink=always` | 2.3 s | none visible | 10.1 s / 0.06 s |
| | Btrfs | `cp -a` plain | 3.0 s | 1.78 GB | 2.8 s |
| | XFS | `cp --reflink=always` | 1.8 s | 64 MB | 8.7 s / 0.06 s |
| | XFS | `cp -a` plain | 1.3 s | 1.98 GB | 2.8 s |
| | ext4 | `cp -a` plain | 2.5 s | 1.95 GB | 3.4 s / 0.11 s |
| Fusor + `target/` (34,039 entries, 4.65 GB) | APFS | `clonefile` on the directory | 0.33 s | 13 MB | 0.04 s |
| | APFS | `cp -c` | 4.0 s | 13 MB | 0.05 s |
| | APFS | `cp -R` plain | 21.2 s | 4.65 GB | 0.05 s |
| | Btrfs | subvolume snapshot | 0.005 s | none visible | 0.004 s |
| | Btrfs | `cp --reflink=always` | 0.36 s | none visible | 0.01 s |
| | XFS | `cp --reflink=always` | 0.41 s | 20 MB | 0.01 s |
| | ext4 | `cp -a` plain | 6.3 s | 4.66 GB | 0.03 s |
| axios + `node_modules/` (17,636 entries, 210 MB) | APFS | `clonefile` on the directory | 0.20 s | 6 MB | 0.08 s / 0.02 s |
| | APFS | `cp -R` plain | 6.8 s | 218 MB | 0.09 s |
| | Btrfs | `cp --reflink=always` | 0.19 s | none visible | 0.02 s |
| | XFS | `cp --reflink=always` | 0.21 s | 11 MB | 0.03 s |
| | ext4 | `cp -a` plain | 0.23 s | 218 MB | 0.02 s |

What the numbers say:

- **APFS: clone the directory with one `clonefile` call.** It is 12 times faster than `cp -c` and 40 times faster than a plain copy for the kernel, and it uses almost no space. The kernel checkout itself is cheaper to clone from a template (0.94 s) than to check out (9.7 to 11.2 s). On APFS, then, a task should start from a template even when there is no setup step. For the setup case, npm took 7.3 s to install axios with a warm cache, against 0.2 s for the clone.
- **Btrfs: snapshot a subvolume when the harness can.** A snapshot keeps inode numbers, so the first status stayed fast without the index settings. The spike ran as root. As far as I know, an ordinary user can create a subvolume, but deleting one needs the `user_subvol_rm_allowed` mount option or a recent kernel; this was not tested. The harness should fall back to `cp --reflink=always` when a snapshot fails.
- **XFS: `cp --reflink=always`.** It saves the space; in this warm-cache VM it saved no time.
- **ext4 fallback: `cp -a` of the whole template.** A plain copy was 2.5 s for the kernel tree, against 3.9 s for a fresh `--shared` clone and checkout, and both use the same 1.95 GB. For Fusor with `target/`, both paths copy the 4.66 GB of setup output. The copy is also one step instead of two. An earlier draft chose the fresh checkout "because a copy costs the full size", but a checkout costs the same size, so that reason did not hold. Both are warm-cache figures. A cold cache would read packed objects for a checkout and 1.9 GB of loose files for a copy; that case was not measured.
- **Hardlinked copies (`cp -al`) are fast but unsafe** (ext4: kernel 0.36 s, 27 MB). Every file in the task shares an inode with the template. An agent's in-place write, such as `>>`, a truncate or a build tool that rewrites in place, would change the template for every later task. This is the same failure as hardlinked objects, so it is not a fallback.
- **Set the minimal stat check in the template.** After any copy except a Btrfs snapshot, the first status rehashed the whole tree: 14.8 s on APFS and 8.7 to 10.1 s after a reflink on Linux. That is slower than after a plain copy, because the reflinked files' pages are not cached. With `core.checkStat=minimal` and `core.trustctime=false`, git compares only whole-second mtime, size and mode. Clonefile, `cp -p` and `cp -a` keep mtimes, so the tree reads as clean in 0.06 to 0.94 s (single runs). git's racy-entry check still covers edits made in the same second as the index write.
  The limit: a rewrite that keeps the size and restores the mtime is invisible to `status` and `add` in the task. `touch -r` does this, and so do tools that preserve timestamps. Under the default settings, the changed ctime and inode would catch it. The harness therefore never captures a result through the task's own index. Rule 2's walk reads every file, or uses a stat cache that includes ctime, so it is not affected.
- **Untested: whether the copied setup output still works at its new path.** The spike measured copy cost and `git status`, not a no-op build. A reviewer's check found the following:
  - with cargo, a proper workspace copied with `cp -Rp` stayed fresh;
  - a crate with a path dependency outside the workspace rebuilt;
  - Python virtualenvs are known not to relocate.

  M1 must check a template by re-running its setup or build command as a no-op in the first copy, and must not cache templates whose output does not relocate.

## Attacks

`attacks.sh` builds every repo it touches from scratch, under its own directory. It was run on the Mac (git 2.54.0) and in a Linux container (Ubuntu 24.04, git 2.43.0), and the results matched. The first run of the original cases used the ext4 loop image; all cases were then re-run in a plain container after the review. The outputs are `results/mac-attacks.txt` and `results/linux-attacks.txt`. In each case the "agent" runs inside its checkout, and the "user" then works in their own repo as usual: `git status`, then merging the agent's work.

| Case | Hook (`post-merge`) | `core.fsmonitor` | `git stash clear` | User repo config, hooks, refs |
|---|---|---|---|---|
| Linked worktree (control) | ran in the user's repo | ran on the user's `git status` | user's stash emptied | changed |
| Task clone (`--shared` from the harness repo, no remote) | did not run from the git dir (a hook committed in the tree did; see below) | did not run | user's stash kept | unchanged |

More cases, all against scratch repos:

- **Fetching committed work from the task clone ran nothing.** The agent planted `core.fsmonitor`, `uploadpack.packObjectsHook`, `core.alternateRefsCommand` and a `pre-push` hook. The harness then fetched the task's `HEAD` into the harness repo with its own flags. Nothing ran, and the harness repo's config, hooks and refs were unchanged. That proves less than it seems, though:
  - only `uploadpack.packObjectsHook` is a setting the upload side reads and refuses from repo config;
  - fsmonitor is not used by a fetch;
  - `pre-push` runs only on the pushing side;
  - `core.alternateRefsCommand` is honoured from repo config, but only when the clone receives.

  In a follow-up test, the harness running `git fetch` *inside* the task clone, and the harness pushing *into* it, both ran the planted `core.alternateRefsCommand`. Hence rule 3: the harness never fetches into, or pushes into, a task clone. Upload-pack still loads the clone's config, so an unsandboxed fetch from the clone is now ruled out as well (rule 3); this test shows only that the keys planted here did not fire on it.
- **Porcelain git in the task clone is not safe, even with overrides.** A plain `git status` by the harness in the task clone ran the planted fsmonitor. The agent then planted `* filter=evil` in `.git/info/attributes` and defined `filter.evil.clean` in the clone's config. A `git -c core.hooksPath=/dev/null -c core.fsmonitor=false add -A` in the task clone ran the filter. Capturing the same uncommitted change with the harness repo as `--git-dir`, the task directory as `--work-tree` and a harness index (`read-tree` of the base, `add -A`, `write-tree`) ran nothing in this case, and the captured tree held the change. That route was rule 2 until fix round 3. It fails once the worktree holds an embedded repo, as the next bullet shows.
- **Giving git the worktree at all is not safe.** The agent made `sub` a repo with a planted filter and an index without stat data. The harness-repo-as-`--git-dir` capture with a persistent index then ran the filter on its second capture, because `add -A` runs `git status` inside `sub`. In a base with a submodule at `lib`, the agent made `lib` a repo at the gitlink's commit with the same filter. A fresh-index capture ran it on the first capture. The Fusor-side capture ran nothing in either case. It stored `sub` as plain files without `sub/.git` and flagged it. It kept `lib` as the base's gitlink and flagged it. Hence rule 2 as it now stands.
- **Replacing `.git` redirects any git that uses the task's git dir.** The agent replaced its `.git` with `gitdir: <user repo>/.git`. A harness `git -C <task> add -A; commit`, with the hook and fsmonitor overrides, moved the user's `HEAD`. A harness fetch from the task got the user's own `HEAD` as the "result". An `lstat` check refused this gitfile. But a real `.git` directory holding `HEAD` and a `commondir` file that points at the user's repo passed the same check, and git in the task resolved to the user's `.git`. The round-2 capture, with the harness repo as the git dir, and the Fusor-side capture both left the user's `HEAD` unchanged, captured the agent's file and no `.git` path. An explicit `--git-dir=<task>/.git` commit, by contrast, moved the user's `HEAD`. Hence rule 3.
- **Hooks carried in the tree reach the user.** The user's repo had `core.hooksPath .hooks`. The agent committed `.hooks/post-checkout` and `.hooks/post-merge` in a `--shared` task clone with no remote, and the result was fetched into the harness repo and from there by the user. The user's `git checkout` of the result ran the agent's `post-checkout`, before any review. `git merge` then ran `post-merge`. The harness's `git diff --name-only` named both paths. Fusor's own repo runs hooks this way (`.githooks`). Hence rule 4.
- **No remote does not stop a push.** `git push` with no remote fails ("No configured push destination"). But `git push /path/to/user/repo HEAD:refs/heads/x` from the task clone created a branch in the user's repo. The guard is the sandbox's write rule, which must deny the user's repo, `~/.fusor/repos` and the template directory (rule 1). A task that can write to a template can plant config, hooks or a poisoned `node_modules` for every later task. With the sandbox off, which is the default, a task clone separates git state but contains nothing, as the design review already noted for ADR-002.
- **Hardlinks are a write path into the source repo.** A `--local` clone of the user's repo shared 10 object files with it by inode. Making one writable and overwriting 16 bytes in place, from inside the task clone, left the user's repo failing `git fsck`. The same write through a `--local` clone of the harness repo corrupted the harness repo, and the user's repo stayed clean. A `--shared` clone shares no inode: its objects are reached only through the alternates path, outside the task directory, where the sandbox denies writes. From memory, not checked in this spike: upstream git fixed a related case for repos owned by another user in 2.45.1 (CVE-2024-32020). The same-user case shown here is how hardlinks work, and it is not a bug.

## Open items for M1

- The probe-and-fallback code, the template cache and its eviction. Templates are keyed by harness repo, base commit and a hash of the setup command and lockfiles.
- How the harness delivers a task's result to the user's repo. The test merged by fetching from the harness repo. M1 should fix the ref names and say whether the user or the harness runs the merge.
- Whether to build the harness repo by reflink on CoW filesystems (above), to save its one-time copy.
- Creating and deleting Btrfs subvolumes as an ordinary user, on the kernels Fusor supports.
- A relocation check for templates (re-run the setup or build command as a no-op in the first copy).
- Partial-clone user repos (`--filter`): untested.
- A regression check in M1's sandbox probe that a task cannot hardlink a file from the harness repo or the user's repo into its directory. A reviewer confirmed this on macOS with a Seatbelt profile; it is untested on Linux.
- Cold-cache copy and checkout times on ext4.
- I did not consult other harnesses' source for this spike.

## Deviations

- The kernel uses full history rather than shallow, because git ignores `--local` and `--shared` for a shallow source.
- `npm ci` ran with `--ignore-scripts`, and cargo was not built. The Rust setup output is an existing Fusor `target/` copied in.
- Clone timings on Linux come from ext4 only. Btrfs and XFS were used for the snapshot copies.
- The Mac task-clone timings were taken against a harness repo made with `--no-local`, not the chosen copy (see Task clones).
- `results/mac-bare-modes.jsonl` came from a shell loop that was not committed at first. It is now `bare-modes.sh`, and `measure.py --bare-mode hardlink` produces the same variant.
- I could not read ADR-002 in the design doc from the spike session. The attack set comes from the M0 plan's task text and from the design review's quotes of ADR-002.
- The fix-round attack cases were run once on each platform, in scratch repos:
  - in-tree hooks;
  - filter capture;
  - the gitfile and `commondir` redirects;
  - shallow source;
  - template and tag pins;
  - `core.alternateRefsCommand`;
  - the hand-built task clone.
- `capture-cost.sh` uses generated files (100,000 files of 4 KB), not the kernel, and ran once, on APFS only. The fix-round-3 run replaced the round-2 figures in `results/mac-capture-cost.txt`; the fresh-index figures moved from 6.1 to 11.1 s to 9.8 to 11.9 s between runs.
- `capture.py` is a Python prototype. It assumes a SHA-1 harness repo for the cache's blob ids, and it reads whole files into memory.
