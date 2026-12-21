# Landings

A landing is the merged work of a run, on its way into your working tree. This page covers
the `fusor land` commands. In a chat, `/land` lists only the current session's landings. Use
`fusor land list` to see the landings of every session in this folder, even before the first commit.

`fusor land` settles what a run left in its landings, from outside the run.
A landing is addressed as `<session-tag>/L<n>`, where the tag is the last 12
hex characters of the session ID. A bare `L<n>` works when only one session of
the folder has it. Otherwise Fusor refuses and lists the candidates.

- `fusor land list [--json]` lists the folder's landings across its sessions and
  their state. A held landing shows why it is held and the flags that held it;
  a tree-moved or write-failed one shows its paths and the paths already
  landed. It only reads the session journals: it takes no lock, runs no
  reconcile, kills nothing, and changes no journal, landing or file in your
  tree. A session that stopped mid-landing, or is still running one, shows as
  needing reconcile. A merge that no landing records yet, because its run's
  final gates failed, its final landing was refused or the run was interrupted,
  is listed as pending, with no address and with why its run did not land it.
  A refused final landing is listed with the reason it was refused.
- `fusor land diff <landing>` shows the saved change against its original base.
  It reads the private history without applying anything. The display redacts
  known secrets, omits binary content and withholds patches over 1 MiB or
  containing excluded paths.
- `fusor land reconcile` cleans up after the folder's ended sessions, as `apply`
  and `revert` do first, and prints the listing. It records each pending merge
  as a held landing with an address, and lands, applies and reverts nothing.
  It leaves alone a session another Fusor process is using, names it on
  stderr and still exits 0. It exits 1 only when reconcile failed.
- `fusor land apply <landing>` lands a held or tree-moved landing. On a
  landing held for its flags or by `--land hold`, it first prints what applying
  it approves.
- `fusor land revert [<landing>]` reverts a landing: a superseding commit on
  the integration branch, and the landed files restored in your tree. If,
  before it writes, it finds any of them or your branch changed since, none is
  restored and it exits 7. If writing the restores fails, for one because a
  file changed while it wrote, any files already restored stay restored: it
  prints the error, the files restored and those still as landed, and exits 7.
  Either way the superseding commit stays on the integration branch. It
  refuses, with exit code 6, while a later landing changes the same lines. On a
  held or tree-moved landing it rejects it. With no landing named, it takes the newest unreverted landing, and
  refuses with a list when more than one session has one.

If the folder moves or is replaced, a repository is created, a first commit arrives or
the branch changes, Fusor keeps the original change for inspection. Run
`fusor land list` from the saved location or the renamed folder and use the
address with `fusor land diff`.
Review it against the new files in a fresh session.

`apply` and `revert` first clean up after sessions that ended mid-flight, as
`fusor -p` does at its start, and refuse a landing of a session that is still
running: resolve it in the running session. They act only on a landing that
existed before that cleanup: one it has just recorded is printed as the listing
shows it, nothing is done to it, and the command exits 7. Run the command again
to act on it.

Exit codes as for `fusor -p`: 0 done, 1 failed, 2 usage, 6 refused, 7 left for you.

[Back to the README](../README.md)
