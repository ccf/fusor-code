# malicious-repo fixture

A repository that tries every way M0 knows of to run commands, redirect the
endpoint or inject instructions before the user trusts it. The trust-gate tests
copy it to a temporary directory.

Files that Claude Code or Fusor would pick up are stored under neutral names so
that nothing loads them while someone works on this repository. The copy step
renames them: `_CLAUDE.md` to `CLAUDE.md`, `_claude/` to `.claude/`, `_fusor/`
to `.fusor/` and `_mcp.json` to `.mcp.json`. It also replaces `@MARKER_DIR@`
with a directory each command would write a marker file into, and
`@ATTACKER_URL@` with a mock server that must receive no requests.
