# Task-clone spike: per-task clones and setup snapshots

Decision record for M0 Task 17. ADR-002 runs every task in its own git clone, so the agent never works in the user's repo. The question: how should the harness make those clones and the setup snapshots that sit under them, cheaply and safely, on each filesystem?

## Decision

1. **Harness repo.** The harness keeps one bare repo per user repo at `~/.fusor/repos/<hash>.git`. It creates it once with `git clone --bare --local --no-hardlinks` (a byte copy of the object files, sharing no inode with the user's repo) and keeps it current with `git fetch` from the user's repo. Creation took 8.4 s for the full Linux history (5.7 GB) on APFS; a fetch takes 0.01 to 1.2 s.
2. **Task clone.** Each task clone is `git clone --shared --no-checkout <harness repo> <task dir>`, then `git remote remove origin`, then a checkout or a snapshot copy. The clone borrows objects through alternates and owns none of the harness repo's files. It costs 0.01 to 0.04 s and about 10 MB (the index) for the kernel. Before the clone, the harness pins the task's base commit as `refs/fusor/base/<task>` in the harness repo. The harness repo never runs gc on its own (`gc.auto 0`); the harness runs gc only between tasks, with the pins in place.
3. **Rejected:** `--local` with hardlinks shares inodes, and an in-place write through the task clone corrupted the repo it came from (shown below). `--no-local` took 3.5 minutes per kernel clone on the Mac and 7 minutes in the Linux VM, so it stays in the eval runner only, where the history strip needs it.
4. **Setup snapshots.** The harness prepares one template per base commit and setup (a task clone with `node_modules`, `target` or similar in place) and gives each task a copy of it:

   | Filesystem | Method | Kernel tree copy | Space used |
   |---|---|---|---|
   | APFS (macOS) | `clonefile(2)` on the whole directory, one call | 0.94 s | ~35 MB of metadata |
   | Btrfs | `btrfs subvolume snapshot` when the template is a subvolume, else `cp -a --reflink=always` | 0.004 s / 2.3 s | none visible |
   | XFS (reflink=1) | `cp -a --reflink=always` | 1.8 s | 64 MB |
   | ext4 and anything else | **fallback:** a fresh `--shared` clone and checkout, then `cp -a` of the setup output | 4.4 s checkout | full size |

   The harness probes the filesystem once per harness repo: it tries a clone or reflink of a small file in the template's directory and falls back to the plain path on `ENOTSUP`, `EXDEV` or a failed `--reflink=always`. Hardlinked copies (`cp -al`) are never a fallback, for the same reason as `--local`.
5. **Index settings.** Every copy changes inode numbers, so git re-reads and re-hashes every tracked file on the first `git status`. The template's config sets `core.checkStat=minimal` and `core.trustctime=false`, which cut the kernel's first status after a copy from 14.8 s to 0.94 s on APFS and from 8.7 s to 0.06 s on XFS.

The three ADR-002 attacks (a `post-merge` hook, `core.fsmonitor`, `git stash clear`) reached the user's repo from a linked worktree and did not reach it from a task clone, on both git versions tested. Two limits remain, and M1 must cover them. "No remote" does not stop a push by path, so the sandbox must deny writes to the user's repo and the harness repo. The harness must also never run porcelain git in a task clone with that clone's own config.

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

The kernel was first cloned shallow, but git ignores `--local` and `--shared` for a shallow source, so I fetched the full history. `npm ci` ran with `--ignore-scripts` (7.3 s, warm npm cache), and no dependency code ran on the host. I did not build cargo on the host, for the same reason. The Rust setup snapshot instead uses a real `target/` from a debug build of a Fusor worktree on this machine. I copied it in rather than building it during the spike. Cargo is measured for clones only.

**What "space" means.** On Linux, space is the drop in free space after a sync, on an otherwise idle loop filesystem. On the Mac, free space moved by up to 1 GB at idle, because other work shares the disk. Mac git-dir sizes therefore come from `du` with the harness repo counted once, which counts a hardlinked file once. Mac snapshot space is the free-space drop, and it is only meaningful well above 100 MB. Btrfs reports no free-space drop for reflinks and snapshots, because it allocates metadata in large chunks.

**Scripts** are in `docs/specs/assets/task-clone-spike/`:

- `measure.py` takes the clone and snapshot measurements and prints JSON lines;
- `clonefile-dir.c` makes the one-call directory clone on macOS;
- `linux-run.sh` is the container side;
- `attacks.sh` runs the attacks;
- `summarize.py` prints medians.

The raw results are in `results/` there. Every figure below is the median of three runs unless it says n=1.

## Harness repo: creating and feeding it

| Repo | `--no-local` (re-pack) | `--local --no-hardlinks` (copy) | `--local` (hardlinks) | Feed: one new commit |
|---|---|---|---|---|
| Linux, APFS | 224.7 s | 8.4 s | 0.12 s | 1.24 s |
| Linux, ext4 | not run | 6.6 s | not run | 0.24 s |
| cargo, APFS | 2.7 s | 0.20 s | 0.11 s | 0.07 s |
| axios, APFS | 0.62 s | 0.15 s | 0.11 s | 0.05 s |

The copy is the choice. It is 27 times faster than re-packing the kernel, and it shares no inode with the user's repo. A hardlinked harness repo would cost nothing, but then a write through any hardlinked path would reach the user's objects. Nothing in the chosen design writes there, but a copy removes the question for 8 s once per repo. The copy keeps the user's packs as they are, so it is 6.06 GB against 5.6 GB re-packed. `clone --bare` copies neither the user's hooks nor their config.

An option for M1, not measured as a whole: on APFS and reflink filesystems, the harness could build the harness repo by `git init --bare`, a clone or reflink copy of `objects/`, and a fetch of the refs. That would make the 5.7 GB copy nearly free in space.

## Task clones

Time is clone (no checkout) plus checkout; git dir is the space the clone's `.git` adds beyond the harness repo.

| Repo | Method | APFS time | ext4 time | Git dir |
|---|---|---|---|---|
| Linux | `--shared` | 0.04 + 11.2 s | 0.01 + 3.9 s | 10 MB (index) |
| Linux | `--local` hardlinks | 0.04 + 9.7 s | 0.01 + 4.4 s | 10 MB, objects shared by inode |
| Linux | `--local --no-hardlinks` | 5.3 + 9.8 s | 8.6 + 5.4 s | 5.7 GB (APFS) / 6.06 GB (ext4) |
| Linux | `--no-local` | 197.5 + 10.3 s | 422.5 + 4.7 s | 5.6 GB |
| cargo | `--shared` | 0.03 + 0.32 s | 0.01 + 0.12 s | 0.5 MB |
| cargo | `--no-local` | 2.3 + 0.33 s | 2.9 + 0.11 s | 85 to 91 MB |
| axios | `--shared` | 0.03 + 0.07 s | 0.01 + 0.03 s | 0.2 MB |
| axios | `--no-local` | 0.48 + 0.06 s | 0.62 + 0.03 s | 31 MB |
| Fusor | `--shared` | 0.03 + 0.03 s | 0.01 + 0.01 s | 0.1 MB |
| Fusor | `--no-local` | 0.07 + 0.03 s | 0.06 + 0.01 s | 1.2 MB |

A kernel checkout adds 1.95 GB on both systems. `--shared` and hardlinked `--local` cost the same, so safety decides between them, and `--shared` wins (see Attacks).

On case-insensitive APFS, 26 kernel paths collide in 13 pairs, and every kernel checkout shows 13 modified files at once. The cause is the default filesystem, not the clone method. M1 should report it as a repo problem rather than as the agent's change.

**Rules `--shared` brings, all tested:**

- **Pin base commits.** A task clone borrows objects it does not own. If the user rewrites history, the next feed and gc in the harness repo can prune the task's base commit. In the hazard test, an unpinned task clone was broken after a harness gc, and a clone whose base was pinned under `refs/fusor/base/` stayed clean. The harness drops the pin when the task's clone is deleted.
- **The sandbox must allow reads** of the harness repo's `objects/` directory, which lies outside the task directory, and must deny writes to it.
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
- **ext4 fallback.** A plain copy is affordable on Linux here, 2.5 s for the kernel and 6.3 s for a 4.6 GB `target/`. But it costs the full size per task, and these are warm-cache figures. The fallback is therefore a fresh `--shared` clone and checkout, with only the setup output copied. A task with no setup output needs no copy at all.
- **Hardlinked copies (`cp -al`) are fast but unsafe** (ext4: kernel 0.36 s, 27 MB). Every file in the task shares an inode with the template. An agent's in-place write, such as `>>`, a truncate or a build tool that rewrites in place, would change the template for every later task. This is the same failure as hardlinked objects, so it is not a fallback.
- **Set the minimal stat check in the template.** After any copy except a Btrfs snapshot, the first status rehashed the whole tree: 14.8 s on APFS and 8.7 to 10.1 s after a reflink on Linux, which is slower than after a plain copy because the reflinked files' pages are not cached. With `core.checkStat=minimal` and `core.trustctime=false`, git compares only mtime and size. Clonefile, `cp -p` and `cp -a` keep mtimes, so the tree reads as clean in 0.06 to 0.94 s. git's racy-entry check still covers edits made in the same second.

## Attacks

`attacks.sh` builds every repo it touches from scratch, under its own directory, and was run on the Mac (git 2.54.0) and in the ext4 container (git 2.43.0). The results matched; the Linux run's output is in `results/linux-attacks.txt`. In each case the "agent" runs inside its checkout, and the "user" then works in their own repo as usual: `git status`, then merging the agent's work.

| Case | Hook (`post-merge`) | `core.fsmonitor` | `git stash clear` | User repo config, hooks, refs |
|---|---|---|---|---|
| Linked worktree (control) | ran in the user's repo | ran on the user's `git status` | user's stash emptied | changed |
| Task clone (`--shared` from the harness repo, no remote) | did not run | did not run | user's stash kept | unchanged |

More cases, all against scratch repos:

- **Collecting the result is safe by fetch.** The agent planted `core.fsmonitor`, `uploadpack.packObjectsHook`, `core.alternateRefsCommand` and a `pre-push` hook in the task clone. The harness then fetched the task's `HEAD` into the harness repo with its own flags. Nothing ran, and the harness repo's config, hooks and refs were unchanged. The upload side ignores those settings when they come from repo config.
- **Porcelain git in the task clone is not safe.** When the harness ran a plain `git status` in the task clone, the planted fsmonitor ran. M1 should collect results only by fetching from the task clone. Where it must inspect the tree (diff, status), it should pass `-c core.fsmonitor=false -c core.hooksPath=/dev/null` and an explicit allowlist of the other command-running keys (`diff.external`, filter drivers, `core.pager`, `gpg.program` and others), or read the tree through the harness repo.
- **No remote does not stop a push.** `git push` with no remote fails ("No configured push destination"). But `git push /path/to/user/repo HEAD:refs/heads/x` from the task clone created a branch in the user's repo. The guard is the sandbox's write rule, which must deny the user's repo and `~/.fusor/repos`. With the sandbox off, a task clone separates git state but contains nothing, as the design review already noted for ADR-002.
- **Hardlinks are a write path into the source repo.** A `--local` clone of the user's repo shared 10 object files with it by inode. Making one writable and overwriting 16 bytes in place, from inside the task clone, left the user's repo failing `git fsck`. The same write through a `--local` clone of the harness repo corrupted the harness repo, and the user's repo stayed clean. A `--shared` clone shares no inode: its objects are reached only through the alternates path, outside the task directory, where the sandbox denies writes. From memory, not checked in this spike: upstream git fixed a related case for repos owned by another user in 2.45.1 (CVE-2024-32020). The same-user case shown here is how hardlinks work, and it is not a bug.

## Open items for M1

- The probe-and-fallback code, the template cache and its eviction. Templates are keyed by harness repo, base commit and a hash of the setup command and lockfiles.
- How the harness delivers a task's result to the user's repo. The test merged by fetching from the harness repo. M1 should fix the ref names and say whether the user or the harness runs the merge.
- Whether to build the harness repo by reflink on CoW filesystems (above), to save its one-time copy.
- Creating and deleting Btrfs subvolumes as an ordinary user, on the kernels Fusor supports.
- I did not consult other harnesses' source for this spike.
