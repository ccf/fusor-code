# Security notes

This build has no OS sandbox. See [SECURITY.md](../SECURITY.md) to report a flaw.

Fusor reads provider keys from `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and
`OPENROUTER_API_KEY`, or from `~/.fusor/credentials.json` as saved by `fusor setup`.
Commands the agent runs start with provider keys and secret-named variables
removed from their environment, and the file tools deny reads of
`credentials.json`. That is not a boundary: a command runs as you, so a script it
starts can still open the saved key file. On both platforms, use keys with a
spend limit you can live with.

A command can still try to read the key from Fusor's own process. On Linux,
Fusor marks itself non-dumpable at startup, so other processes running as you,
the agent's commands included, cannot read `/proc/<pid>/environ` or its memory.
macOS has no equivalent: `ps eww <pid>` shows another process's starting
environment to any process of the same user, and nothing Fusor does after it
starts can hide it. On macOS, treat any command the agent may run as able to
read the key, and use a key with a spend limit you can live with.

`.fusorignore` (in your repository's root, gitignore syntax, plus
`~/.fusor/fusorignore`) lists paths Fusor keeps out of task checkouts, snapshots,
captures and every tool read: `Read`, `Grep`, `Glob`, `Edit`, `Write` and the
paths a Bash command names are denied in every permission mode, for the lead
with delegation on or off and for every sidekick, and searches skip them. A
listed directory covers everything below it, a path is checked as written and
through its links, and a pattern added during a session stays in force until it
ends, whatever later edits say. Writing `.fusorignore` itself always asks. It is
not a boundary against a process determined to read the files: a sidekick can
still read a dropped file's contents from the harness repository's objects
(`git cat-file --batch-all-objects`), a shell command can reach a listed file in
ways the policy cannot see (a path built at run time, a script that opens it).

## Landings and your own edits

Before a landing writes a file into your working tree, Fusor reads what is there and checks
again that it has not changed; a file that changed is left alone and the landing is reported
as "tree moved". Where the filesystem can swap two files atomically, as macOS APFS and the
common Linux filesystems can, Fusor also checks the file it swapped out and puts it back if
it was not what it expected.

Where the filesystem cannot do that, Fusor checks the file and then renames the new one over
it. An edit you save to that file between the check and the rename is overwritten, on any
kernel and with any timestamps. On a filesystem with coarse timestamps (Linux kernels before
6.13, HFS+, FAT and some network mounts) the exposed time is longer: a same-size edit made in
place within one tick of the filesystem's clock, while the file is being read, is also missed.

Do not edit a file while a landing is writing it. To choose the moment yourself, run with
`--land hold` and apply the landing when you are not editing.

[Back to the README](../README.md)
