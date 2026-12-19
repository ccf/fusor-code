# Fusor security

## Report a vulnerability

Open the [Security tab](https://github.com/ccf/fusor-code/security) on GitHub
and choose **Report a vulnerability**. Keep details out of public issues and
pull requests.

Include your Fusor version or commit, OS, permission mode, relevant flags and
settings, and steps to reproduce. Describe what you expected, what happened
and the impact. Use dummy keys and remove secrets and private code from logs.

Maintainers will follow up privately to reproduce the issue and coordinate a
fix and disclosure date. Please keep details private for 90 days from your
report or until a fix is public, whichever comes first.

## Scope

Failures of folder trust, command approvals, file access, task checkouts,
merges or landings are **in scope**, as are leaks through logs or provider
requests.

Poor model answers alone, bugs confined to third-party services or project
scripts, and the limits below are **out of scope**. Report any new impact
beyond those limits.

## Known gaps in this build

**This build has no OS sandbox or network proxy.** Enabling the sandbox in
user settings stops the run.

- Lead, sidekick and gate commands run as you and can access files outside
  the checkout or send data that Fusor never scans. Use a disposable VM with
  restricted networking for untrusted work.
- Detached processes can survive cleanup. Discard the VM after the run.

### Folder trust

Interactive and `-p` sessions check folder trust before applying project
settings and instructions or calling a model. `--trust` covers the project
root and all subfolders for one run. `fusor trust DIR` trusts that
directory and its subfolders on future runs without checking for new rules.

- **Yes, trust this folder (remembered)** saves the canonical project path
  and the accepted rules in `~/.fusor/trust.json`. This covers the repository
  root but excludes nested repositories and other worktrees. Outside git it
  covers just the current directory. Fusor remembers up to 200 rules and
  16 KiB of allow text. It declines to remember a folder owned by another
  user or writable by everyone. Group write permission alone is fine.
  If saving fails, Fusor tells you and trusts the folder for this session.
  While it waits for the trust file's lock, up to 5 seconds, it says `Saving…`.
- What is trusted, and what is saved, is the path the question showed and no
  other. Before it acts on either Yes answer, of the first question or of the
  one about new rules, Fusor resolves the project's path again. If the path
  now leads somewhere else (the folder was swapped for a link to another
  repository while the question was up), the launch stops with exit 3 and one
  line, `Not started: this folder changed while the question was up. Run fusor
  again.` Nothing is saved, no session starts and no file of either folder is
  sent to a model. The session's trust is for the path shown, as it was
  resolved then, and is never resolved again. `--trust` needs no such check:
  no question was up.
- Before it saves, Fusor also checks the owner and the mode again. If the
  folder is no longer yours or became writable by everyone, nothing is saved:
  Fusor says `Not remembered: this folder changed while the question was up.`
  and trusts for this session only.
- A new rule triggers a review of just the additions, with no row marked.
  `-p` exits 3 instead. Fewer rules need no review. An interactive launch
  removes them from the record so they need approval if they return, and
  never puts a record back that `fusor trust --forget` removed meanwhile.
  `-p` leaves the record alone. A tree grant takes precedence.
- **Use them, and remember this version** replaces the record. If the folder
  was forgotten while that question was up, it stays forgotten: Fusor says
  `Not remembered: this folder was forgotten while the question was up.` and
  trusts for this session only.
- Instruction files can change without a question, and so can the folder's
  `.fusorignore`: only allow rules and the permission mode are checked at
  launch. Fusor identifies a folder by path. Another repository at that path
  can supply its own instructions without a question if it adds no new rules.
- **Trust can make itself permanent.** What is protected: `~/.fusor/trust.json`
  is one of the secret paths, so Fusor refuses the model's file tools, and a
  shell redirection in a command, when they would write it. What is not: a
  program that an approved command runs is not stopped. A folder trusted for
  one session, whose allow rule approves a script, can have that script add
  the folder to `trust.json`, and the accepted rules sit in that same file.
  Review the rules before answering.
- The question shows the permission mode on a row of its own, then every broad
  allow rule, each on its own row, however many there are. A rule is broad
  when it is a bare tool name (`Bash`, `Write`, `Edit`; `Bash( )` is shown as
  `Bash`), when its pattern has a wildcard (`*`, and in a path `?`, `[` or
  `{`), or when it is a path rule for a file tool (`Read`, `Edit`, `Write`,
  `Glob`, `Grep`, `LSP`, `NotebookEdit`): a path such as `Edit(src)` can name
  a directory and then covers everything below it, and Fusor does not look
  at the disk to tell. Bare names come first, then wildcard rules with the
  shorter pattern first, then path rules. Only exact commands, such as
  `Bash(git status)`, are capped: five are shown, and a line counts the other
  exact commands and names the files they are in (`and 7 more exact commands,
  in .claude/settings.json. Read it first.`). The project chooses which five
  are shown, and an exact command can still run code from the project
  (`Bash(sh ./x.sh)`). So no order a project writes its file in
  puts its mode or a broad rule out of view. A question taller than the
  window is not cut: Fusor asks for a taller window and takes no answer
  until all of it is on screen. No row is marked when there are rules. Read
  the files first: trust accepts the full set, including the rules behind
  the count.
  Rules longer than 80 characters end in `… (+N more)`, or in `… (+N more,
  with a wildcard)` when the rule holds a wildcard, which may be in the part
  not shown. Equal-length rules can look identical when only the hidden part
  differs.
- The question names each settings file Fusor could not read, and then marks
  no row either. A trusted load skips such a file. If the file can be read
  later and holds an allow rule or a looser mode, that rule is new and is not
  applied.
  Only regular files up to 1 MiB are loaded, both before and after trust. While
  any folder settings file is larger or is not a regular file, a trusted launch does
  not delegate. A file swapped for a pipe during a delegating session can still
  stall it.
- **Yes, for this session only** loads the project's files. On-demand
  instruction loading stops at nested repositories. With `--trust` or
  `fusor trust` it continues into them.
- A session answer accepts the rules read for the question. `--trust` takes
  the rules at launch without asking. Each later load checks the same bytes
  it applies against that set. A new allow rule, or a mode that is not
  stricter than the accepted one, stops a launch with exit 2: at its own
  load of the settings, at its first policy build and when delegation
  starts, including on `/clear` or `/resume`. Removing a rule, moving it
  between the four files, or a stricter mode needs no approval. Strictness
  is `plan`, `dontAsk`, `default`, `acceptEdits`, strictest first, and no
  mode counts as `default`. `plan` and `dontAsk` are not compared: a change
  from one to the other is new.
- A mode the project drops after you accepted it is not refused: what is left
  is your own mode (a flag, your settings, or `default`), which no project
  can loosen. A fresh launch that meets the change says so in one line, on
  error output and when the chat opens: `This folder no longer sets permission
  mode plan; your own mode, default, applies.` On `/clear` the session's live
  mode stays as it is. A mode made stricter applies at the next launch, which
  says `This folder now sets permission mode plan.` A project's `deny` and
  `ask` rules are not part of what you accept: a project that drops one of its
  own makes things more permissive, back to your own rules, with no line, at
  a later policy rebuild or session.
- A delegating session that detects a new rule on rebuild keeps its last good
  policy and tells you in chat or on stderr in `-p`. New and restarted tasks
  wait until the settings match again or you restart Fusor. A session without
  delegation never rebuilds its policy.
- The message says how to review the new rule: run Fusor again, or, when
  `--trust` gave the trust, run it without `--trust`. Running the same
  `--trust` command again would accept the new rule unseen.
- The check covers `.fusor/settings.local.json`, `.claude/settings.local.json`,
  `.fusor/settings.json` and `.claude/settings.json`. Both local files count even
  when untracked. A pull can add one, or a link or submodule can hold it.
  If you add an allow rule to either local file during a session, Fusor refuses
  it until you restart and accept it. This holds even when you approve a model's
  edit to that file. The rule stays out of force and `/clear` stops with exit 2.
- **Trust lets a project choose where code goes.** A change to `lead.model`,
  `model` or `sidekick.model` in either project Fusor file can send code to
  a different provider or OpenRouter vendor without another question.
  A model change can also raise costs, as can
  `pairEffort`, `effortLevel`, `profile.level`, `autoCompactEnabled` and
  `autoCompactWindow`. Fusor names the source of each project choice in use at
  launch. The project cannot set provider endpoints, credentials, how you pay
  for a provider or the session's dollar limit. In Claude Code settings, only
  permission rules and mode follow edits after the [one-time upgrade](docs/setup.md#upgrading).
- `fusor trust --list` shows what is saved, and `fusor trust --forget [DIR]`
  removes the entry for DIR and for the project that holds it. Known limits of
  the trust file:
  - A Fusor build before this one ignores the `folders` records in
    `trust.json` and drops them the next time it writes the file. It takes no
    lock, so a write of its own beside this build's can lose one of the two
    changes, and it can write back an entry that `--forget` removed. Do not
    run an older build beside this one while you change what is trusted.
  - Fusor refuses a `~/.fusor`, `trust.json` or `trust.lock` that the mode
    bits let others change, or that another user owns. It does not read ACLs:
    an ACL that grants another user write access is not noticed.
  - A `~/.fusor` that others can write and that holds no `trust.json` does not
    stop a launch. Nothing is trusted from it, but your settings are read from
    it, a provider's base URL included, so another user could change where
    your code is sent. Each launch warns with the directory, its mode and
    `chmod 700`. Fix it when you see the line.
  - A key that appears twice in a hand-edited `trust.json` is read as its last
    value. Only two spellings of one folder path (`/a/b` and `/a/b/`) are
    refused.
- Trust survives branch changes. Check project settings, instructions and
  scripts before granting trust and after switching branches.
- Files and tool output can mislead a model through prompt injection. The
  planned sandbox, injection and safety scenario tests are missing, so review
  proposed commands and changes yourself.

### Without the folder's files

**No, start without this folder's files** skips project settings and
instruction files. `--no-trust` does the same even in a trusted folder.
A bare `fusor` starts this way in your home directory, its parents and `/`.
The lead works alone. Fusor skips git discovery.

- **The folder's `.fusorignore` can only hide more.** Fusor still reads it at the
  project root, apart from `~/.fusor/fusorignore`: a path is hidden when either
  file hides it. Lines in the folder's file that start with `!` are not applied,
  and Fusor says so in one line when it drops any. So the folder's file cannot
  un-hide what your own file hides. In a session that loads the folder's files,
  the folder's file is read after yours and can override it, `!` lines included.
- **Your own instruction files cannot bring the folder's files in.** When
  `~/.claude/CLAUDE.md`, a file in `~/.claude/rules`, or anything they import at
  any depth leads to a path inside the project (an `@/path/in/project`
  import, a symbolic link), Fusor does not read it, and so reads nothing it
  imports in turn. It names the file that asked and the path that was skipped.
  A path that passes through the project at any step is skipped, not only one
  that ends there: Fusor follows the path one link at a time, so a link the
  folder's author placed in the project cannot send your import on to some
  other file of yours. A path whose links cannot be followed is skipped too.
  There is no exception for a configuration directory inside the project: if
  `~/.claude` links into the project, `CLAUDE_CONFIG_DIR` points into it, or
  the project is that directory, your instruction files there are skipped like
  any other file in the folder, and the lines say so. This holds for an ordinary
  folder you chose not to trust (the **No** answer, `--no-trust`). It does not
  hold in your home directory, a directory above it or `/`: there, being inside
  the project says nothing about who wrote a file, so your own instruction
  files, their imports and their links load as they always did, with no
  skip. The exposure that remains: in such a session, an import or a link of
  yours that points into a repository below your home directory still loads
  that repository's file.
- **Nothing is asked when it cannot be answered.** `-p`, a launch whose error
  output is not a terminal (`fusor 2>file`) and a terminal whose `TERM` is
  unset, empty or `dumb` get no question in an untrusted folder. Fusor prints
  how to use `fusor trust`, `--trust` or `--no-trust`, and exits 3.

This keeps the folder from configuring Fusor. It is not a sandbox, and it does
not make the folder's code safe.

- **The person's own allow rules still apply.** A rule in `~/.fusor/settings.json`
  or `~/.claude/settings.json` such as `Bash(npm test:*)` approves a command that
  runs the folder's scripts, with no question.
- **The lead still reads the folder's files when asked,** and what it reads
  reaches the model as content. Text in a file can still try to steer it.
- **A command the lead runs,** once approved, runs in the folder: `git status`
  there reads the folder's git configuration.
- **Three things of your own can still reach into a folder you declined,** each
  only through a link or a variable you set yourself. They are known limits and
  are not closed here. Your own settings file (`~/.fusor/settings.json` or
  `~/.claude/settings.json`) that is a link to a file inside the folder loads
  as yours. A `~/.fusor/fusorignore` that is a link to a file inside the folder
  keeps its `!` lines. And a `FUSOR_HOME` set to a directory inside the folder
  is read as your own Fusor home.
- **The person's path-scoped rules do not load.** `~/.claude/rules` files with
  `paths` load on demand, and the on-demand loader is built only for a trusted folder.
- **A resume across trust states is refused,** both ways. A session with
  nothing recorded was started with the folder's files. Use `--no-trust` to
  resume one started without them. A session whose journal cannot be read is
  resumed by neither kind of launch, since Fusor cannot tell which it was.
  `--continue` never falls back to an older session, and the session picker
  explains why a session cannot be chosen.
- **Do not resume such a session with an older build of Fusor.** A build from
  before this session existed does not understand the journal entry that
  records it. It reports the session's journal as corrupt and falls back to
  the launch's permission mode, and with `--trust --continue` it loads the
  folder's settings and instruction files into the session.

### Permissions

Fusor starts in `default` unless settings or `--permission-mode` override it.
The interactive lead normally asks before editing. `acceptEdits` allows
ordinary project edits. `plan` blocks edits and limits commands to those
classified as read-only. `dontAsk` denies actions that need approval.

- **There is no `auto` reviewer.** Run interactively to answer approval
  prompts, since `-p` refuses tool calls that need approval even in `auto`.
- `bypassPermissions` skips many prompts, including some for protected files.
  Use it only in isolation.

### Command approvals

Fusor checks each parsed command against deny rules first, then ask rules,
then allow rules. Read-only and explicitly allowed commands can run without
a prompt.

- **Wildcards** span spaces. Prefer a specific rule over `Bash(make *)` or
  `Bash(make:*)`, which match `make` alone and with arguments.
- **Lasting approvals** can grant each part of a compound command separately
  for the task or session. Approve once if scripts could change.
- A command in your message on its own line or in backticks can count as
  approval for a delegated task's **acceptance check**. Quote only commands
  you would approve.

### What the parser can miss

- If Fusor cannot parse a loop header, one prompt can hide a denial in the
  body. Reject the loop and ask for separate commands.
- Builds, tests, package scripts, Git hooks and configured diff or merge tools
  can run unseen code, including a push or deployment. Inspect them first,
  since changes can run before merge approval.
- Fusor can miss directory changes with `make -C` or `env -C` and mistake
  programs supplied through files or standard input for data. Check the
  working directory, input files and redirections.
- Deletion checks can miss protected files under `.git`, deep in a directory,
  or targeted through variables, braces, `find -delete` or `xargs rm`.
  Verify targets and back up first.
- Deep or non-ASCII paths and malformed globs can slow checks, and large
  trees of links can trigger prompts. Narrow the paths and retry.

### Keys and secrets

`fusor setup` saves accepted keys you enter in `~/.fusor/credentials.json`
as plain text (mode `0600`, under `$FUSOR_HOME` if set). Fusor refuses to
load the file if the group or others have any permissions. Environment keys
take precedence and setup never saves them.

Keep `~/.fusor/chatgpt-auth.json` and `chatgpt-auth.json.tmp` private. Fusor
writes both with mode 0600. Programs running as you can read them. Never share
the printed sign-in URL or tokens. Check the account before accepting it.
By default, Fusor passes the URL to the system opener as an argument that
other local users may see while it runs, so use `fusor login --no-browser`
on a shared machine.
A disconnect in ChatGPT settings may take effect here only at the next
refresh. `fusor logout --forget` deletes the local record without revoking tokens.

For a remote machine, move the file over SSH without leaving a copy. Keep
each machine's own `host-id`. Or forward the callback with
`ssh -L 1455:127.0.0.1:1455 <remote>`, run `fusor login --no-browser --port 1455`
there and open the URL locally.

Fusor exchanges the code, refreshes tokens and requests revocation only at
`https://auth.openai.com`. Plan requests go only to `https://api.openai.com/v1/models`
and `https://api.openai.com/v1/responses`. Setting `providers.openai.baseUrl`
blocks plan use. Only your home settings and run flag can override the default access.

- Programs running as you can read the key file. Use keys with spending limits.
- Fusor strips provider keys and secret-named variables from command
  environments, but on macOS other processes running as you can read Fusor's
  starting environment. Remove unrelated secrets before launch.
- `.fusorignore` filters tool reads and task checkouts, but scripts can reach
  ignored files and committed copies in Git objects. Keep secrets outside the
  repo and its history.
- Fusor can miss a `.gitignore` exception that brings back a secret file.
  Review `!` patterns with POSIX character classes by hand.
- Git fetch, pull and push can reveal remote URLs even after stripping
  credentials. Keep sensitive details out of those URLs.

### Redaction

Fusor masks known secrets, selected token formats and PEM private keys in
tool results before logging or sending them. Known secrets are provider keys
and values of secret-named environment variables, each at least eight
characters long.

- Short, unknown, split or encoded secrets can slip through. Keep them out
  of command output.
- Fusor can log model replies unchanged. Check logs before sharing them.
- Fusor blocks known values in model requests, but a typed token can be saved
  and sent if only its format matches. Never paste secrets into prompts.

### Where code goes

The lead provider gets your prompt and conversation. A sidekick provider gets
the task brief and plan context. Both can receive instructions, paths, tool
definitions and results, including source code and command output. OpenAI
and OpenRouter also receive a session ID on metered requests. ChatGPT plan
requests omit the session cache key.

With direct access to both, the default pairing sends lead requests to Anthropic
and sidekick requests to OpenAI. Otherwise an OpenRouter key routes both
through OpenRouter to those providers. With only an Anthropic key, Anthropic
handles both.

- Settings and flags can change providers without a separate confirmation.
  Check both models before sending code or run only the lead with
  `--no-delegate`.
- A custom provider URL receives the key even during setup. Verify the endpoint
  before running `fusor setup`.
- OpenRouter requests set `data_collection` to `deny` but do not require zero
  retention by default. Check provider policies before sharing private code.
