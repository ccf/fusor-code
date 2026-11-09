# Claude Code config format inventory
Reference for Fusor's support of configs and plugins in Claude Code format. Taken from Anthropic's public docs on 2026-11-06; nothing here was tested against a running Claude Code. "UNDOCUMENTED" means not found in the pages read, so Fusor chooses its own behaviour there. Difficulty and security notes are judgement, not documentation.
Do not extend this from leaked source, the installed binary or the npm bundle. Public docs and observed behaviour as a user only. Start at https://code.claude.com/docs/llms.txt.

## Plugin system

### marketplace.json: location and top-level fields

PATH: <root>/.claude-plugin/marketplace.json. Relative sources resolve from <root>, not from .claude-plugin/. A file elsewhere needs extraKnownMarketplaces with source.path, because marketplace add has no option for it.
REQUIRED: name; owner (owner.name required, email and url optional); plugins (array).
OPTIONAL: $schema (ignored at load); description (validate warns if missing); version; metadata.description; metadata.version; metadata.pluginRoot (directory for bare source names); forceRemoveDeletedPlugins (bool, uninstalls removed entries on users' machines); allowCrossMarketplaceDependenciesOn (string array; only the root plugin's marketplace list applies); renames (old name to new name or null).
NAME RULE: letters, digits, . _ -; starts alphanumeric; no '..'.
EDGE: unknown keys are ignored at load and warned by validate. Each entry is validated alone, so one bad entry does not fail the marketplace. One marketplace per name per user.
RESERVED: official, community and directory names unless sourced from github.com/anthropics/; impersonating names and any non-ASCII name; alternate spellings of a reserved name; inline, builtin, skills-dir, synced, claude-plugin-test; npm, pip, uv, cargo, github, gh in any case; JS object member names (constructor, toString and so on); the claudeai- prefix; the <owner>-<repo> download folder of a registered GitHub marketplace. A registered marketplace with an imitating name stops loading.

**Undocumented:** UNDOCUMENTED: the exact impersonation algorithm (only examples and the spelling-normalisation rules are given). Duplicate-JSON-key handling. A maximum marketplace.json size for non-URL sources. How metadata.version and top-level version interact when both are set (described only as an alternate location). Hosted JSON Schema content not checked.

**Difficulty:** low for parsing; medium for the reserved-name rules

**Security:** Name squatting is the documented threat, hence the source-bound reserved names. Non-ASCII and bidi characters are refused. Treat marketplace text as untrusted display data. Fusor must decide whether to keep the Anthropic-source binding (recommend yes, for parity).

**Source:** https://code.claude.com/docs/en/plugins/marketplace-reference.md

### Marketplace plugin entries and strict mode

REQUIRED: name, source. An entry also accepts every plugin.json field except the directory-listing fields.
ENTRY FIELDS: description, version, category, tags, strict (default true), relevance, dependencies, defaultEnabled (default true), displayName, metadata (not read), headers (archive download only; a same-named header replaces the marketplace source's), headersHelper (needs strict:false).
COMBINING: no plugin.json means the entry is the manifest, regardless of strict.
plugin.json present and strict true: entry commands, agents, skills, outputStyles and themes are appended; entry hooks replace manifest matchers per event. Entry mcpServers, lspServers, userConfig and channels do not apply.
plugin.json present and strict false: any entry component field gives 'has conflicting manifests' and the plugin fails to load.
PRECEDENCE: entry wins for defaultEnabled and display fields; manifest wins for version. enabledPlugins uses the entry name; components are namespaced under the manifest name.
EDGE: entry hooks must be an inline object. A path or array passes validate but never runs. A root-source entry listing skills loads only those subdirectories.

**Undocumented:** UNDOCUMENTED: what relevance does beyond suggestions (relevance page not read). category and tags value limits. Order when appended components collide with manifest ones.

**Difficulty:** medium

**Security:** The two-name model lets an entry present one name while components use another, so show both at install. An entry can add components the plugin author never shipped. headers can carry credentials; the docs say a cross-origin redirect drops them and that routing or identity headers are dropped.

**Source:** https://code.claude.com/docs/en/plugins/marketplace-reference.md ; https://code.claude.com/docs/en/plugins/manifest-reference.md

### Plugin sources (entry.source)

RELATIVE: string, must start with ./ ('.' means root; a bare name is allowed under metadata.pluginRoot). No '..'. Backslash refused on macOS and Linux.
github: repo, ref, sha.
url: url (https, http, file or git@ git URL), ref, sha.
git-subdir: url (or owner/repo), path, ref, sha; sparse, partial clone.
npm: package (name, name@version or https tarball), version, registry. Install scripts never run. Refused: git addresses, file: paths, npm: aliases, tarballs on github.com, gist, gitlab.com (except its npm registry path), bitbucket and git.sr.ht, and http tarballs or registries other than the user's own default.
archive: url (https only; no loopback, link-local or metadata hosts), sha256 (64 hex). Plugin root at the top of the zip or one directory down. Limits: 256 MiB download, 120 s, 5 redirects; 100,000 entries, 512 MiB per file, 1 GiB total, ratio 50x.
command: command (printable ASCII, at most 500 chars, no run of 4+ spaces), timeout (1-600 s, default 60), mode (copy or link). Run through sh or cmd.exe from the home directory; must print exactly one absolute path and exit 0. Rejected output: no plugin content, session dir or its parent, UNC path, or (copy mode) over 256 MiB or 20,000 entries. Link mode links top-level entries, skips node install, refuses escaping symlinks, not on Windows.
sha: full 40-char lowercase; checked out when both ref and sha are set.
Submodules: only those holding plugin files, with fallback rules for root plugins.

**Undocumented:** UNDOCUMENTED: git clone flags beyond the sparse and partial-clone descriptions. Clone timeout value on this page (an anchor names 120 s; troubleshooting not read). Zip symlink and path-traversal rules. Case-collision handling in zips.

**Difficulty:** high

**Security:** Highest-risk row. command runs arbitrary shell, and headersHelper likewise; both need explicit acceptance of the exact string. Run fetch and unpack with no lifecycle scripts, with zip-bomb and zip-slip limits and SSRF host blocks. Refuse a downloaded plugin that tries to run anything at fetch time. Sidekick sandboxes do not cover this, because the docs state that plugin hooks and servers run outside the sandbox.

**Source:** https://code.claude.com/docs/en/plugins/marketplace-reference.md ; https://code.claude.com/docs/en/plugins/host-marketplace.md

### Marketplace sources and add input parsing

TYPES AND FIELDS: url (url, headers, headersHelper; fetches only the JSON, so relative plugin paths cannot resolve; 5 MiB, 10 s); github (repo, ref, path, sparsePaths); git (url, ref, path, sparsePaths); file (path; root is two levels up from the file); directory (path); settings (name, plugins, owner; inline catalog, object sources only); npm (parses, but fails: 'NPM marketplace sources not yet implemented'). skipLfs is accepted with no effect.
POLICY-ONLY: hostPattern, pathPattern, skills-dir, owner/* (repo wildcard).
ADD PARSING: owner/repo, owner/repo#ref or owner/repo@ref gives github. user@host:path[.git][#ref] gives git. An http(s) URL ending .git, containing /_git/, or a github.com or gitlab.com repo gives git. Any other http(s) URL gives url. ./, ../, / or ~/ paths give directory, or file for .json.
The type names url, git and github mean different things as a marketplace source and as a plugin source.
ERRORS: 'Invalid marketplace source format. Try: owner/repo, https://..., or ./path'; a bare host is rejected as invalid shorthand.

**Undocumented:** UNDOCUMENTED: regex semantics and engine for hostPattern and pathPattern. Normalisation for URL equality in policy lists beyond the stated github.com spelling rule. Whether ~ expansion applies inside settings-declared path values.

**Difficulty:** medium

**Security:** Local file and directory sources load in place with no copy, so a repo-relative path could point into untrusted content. Repo extraKnownMarketplaces are honoured only after trust and ignored silently otherwise. Fusor: keep that.

**Source:** https://code.claude.com/docs/en/plugins/marketplace-reference.md ; https://code.claude.com/docs/en/plugins/cli-reference.md ; https://code.claude.com/docs/en/settings-reference.md

### Marketplace add, update, remove and trust flows

ADD: claude plugin marketplace add <source> [--scope user|project|local, default user] [--sparse paths...] [--claudeai] [--json]; /plugin marketplace add [source]. Writes known_marketplaces.json and extraKnownMarketplaces in the chosen settings. Installs missing dependencies of installed plugins. Prints 'Successfully added marketplace: <name>'.
LIST: marketplace list [--json] (name, source, repo, url, path, ref, installLocation).
UPDATE: marketplace update [name] refreshes listings. With no name, installed plugins are left alone and --json is refused. A ref marketplace tracks that ref's latest commit.
REMOVE: marketplace remove <name> [--scope]; without --scope removes from all scopes. Removing the last declaration deletes the cache and uninstalls its plugins, with their options, secrets and data.
ONE-STEP: plugin install <name> --marketplace <source>. The session form confirms the source first; the shell form adds without confirmation and declares in user settings even with --scope project.
FIRST RUN: the official marketplace auto-registers on the first interactive terminal session (off with CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL=1).
BACKGROUND: after session start, declared but unknown marketplaces are cloned, then plugins reload; a changed source re-fetches and prints 'Plugins changed. Run /reload-plugins to activate.'
TRUST WARNING: the same text at every install, whatever the marketplace; pluginTrustMessage appends to it.
PRIVATE GIT: uses existing credentials and never prompts; askpass off; SSH needs known_hosts and a key with no passphrase prompt; owner/repo tries SSH then HTTPS unless CLAUDE_CODE_PLUGIN_PREFER_HTTPS=1.
ORG POLICY: strictKnownMarketplaces (allowlist, [] blocks all), blockedMarketplaces (checked first).

**Undocumented:** UNDOCUMENTED: ordering and locking for concurrent writers of known_marketplaces.json (the changelog mentions a fixed race, but gives no contract). Retry and backoff for background clones. Whether `marketplace add` shows any trust prompt for third-party sources (the documented warning is on the plugin details pane).

**Difficulty:** medium

**Security:** Background clone at startup from settings is network activity driven by config, so gate it on trust for repo settings. Disable git prompts and hooks during the clone. Fusor: consider stronger confirmation than Claude Code's shell one-step form.

**Source:** https://code.claude.com/docs/en/plugins/cli-reference.md ; https://code.claude.com/docs/en/plugins/install.md ; https://code.claude.com/docs/en/plugins/loading.md ; https://code.claude.com/docs/en/plugins/security.md ; https://code.claude.com/docs/en/plugins/org.md

### plugin.json manifest

PATH: <plugin>/.claude-plugin/plugin.json. Optional. Without it, the default layout loads and the name comes from the marketplace entry or the directory (--plugin-dir).
REQUIRED when present: name (no spaces, @, :, path separators, control or bidi characters; kebab-case).
FIELDS: $schema, displayName, version (not checked as semver), description, author {name required, email, url}, homepage (must parse as a URL or load fails), repository (not validated), license, keywords, metadata (not read), icon, documentationUrl, supportUrl, privacyPolicyUrl, termsOfServiceUrl (directory-listing only, not read), defaultEnabled (default true), dependencies, settings (only agent and subagentStatusLine take effect), userConfig, types (mod .d.ts), channels, skills, commands, agents, hooks, mcpServers, lspServers, outputStyles, workflows, experimental {themes, monitors, evals}. Top-level themes and monitors still load, with a warning.
UNKNOWN KEYS: top-level stripped with a warning. Inside userConfig options, channels entries, lspServers configs and monitors entries they are errors and the plugin does not load.
PATHS: must start with ./ (skills also accepts '.'; mcpServers also accepts an https bundle URL), stay inside the root and exist. Errors: '<component> path escapes plugin directory: <path>', '<component> path not found: <path>'.
A plugin-root CLAUDE.md is NOT loaded (validate warns).
NAME CHECKS: claude-, anthropic-, anthropics-, cc-plugin- prefixes and similar names are validator errors, yet Claude Code still installs and loads them.

**Undocumented:** UNDOCUMENTED: the failure behaviour of invalid JSON beyond the validator verdicts on the pages read (troubleshooting not read). Symlink rules for manifest paths other than the stated cross-plugin allowance. Maximum manifest size.

**Difficulty:** low

**Security:** A manifest declares code-running components. Enforce containment after symlink resolution. Backslashes are rejected on macOS and Linux. Show component commands, not only names.

**Source:** https://code.claude.com/docs/en/plugins/manifest-reference.md ; https://code.claude.com/docs/en/plugins/loading.md

### Plugin directory layout and how keys combine with defaults

DEFAULTS: skills/<name>/SKILL.md (a root SKILL.md with no skills/ and no skills key loads as one skill); commands/ (flat .md); agents/ (.md, recursive); hooks/hooks.json; .mcp.json; .lsp.json; output-styles/; workflows/ (.js); themes/; monitors/monitors.json; bin/; settings.json; evals/.
REPLACES DEFAULT: commands, agents, outputStyles, workflows, experimental.themes, experimental.monitors. Warning: 'Default <folder>/ folder is ignored because the manifest sets "<key>"'; no warning if the key points inside that folder.
ADDS TO DEFAULT: skills.
MERGES (default file first, later names replace earlier): hooks, mcpServers, lspServers.
FORMS: agents entries must be .md files (no directories); skills entries must be directories; commands takes a path, an array, or a map {name: {source|content (exactly one), description, argumentHint, model, allowedTools}}; a hooks file needs the top-level 'hooks' wrapper while inline is the bare event map; mcpServers accepts .json, .mcpb/.dxt path or URL, inline map, or an array of those.
The plugin's .mcp.json may omit the mcpServers wrapper. .lsp.json has no wrapper.

**Undocumented:** UNDOCUMENTED: scan order within a directory, except that it affects 'first loaded' outcomes. Hidden-file handling during scans. Behaviour for non-.md files in commands/ and agents/.

**Difficulty:** medium

**Security:** Bundle (.mcpb, .dxt) extraction into .mcpb-cache/ under the plugin root is another unpack path, so apply the archive limits. Bundle URLs are remote code; the docs skip them for repo plugins.

**Source:** https://code.claude.com/docs/en/plugins/manifest-reference.md ; https://code.claude.com/docs/en/plugins/components.md

### Install scopes, enable and disable

SCOPES: user (~/.claude/settings.json, default), project (.claude/settings.json), local (.claude/settings.local.json), managed (update only, not install).
KEY: enabledPlugins {"name@marketplace": bool}. No entry at any scope falls back to defaultEnabled.
PRECEDENCE, low to high: --add-dir (only true has an effect) < user < project < local < flag (--settings) < managed. Merged per id: the highest source mentioning the id wins. Managed true force-enables; managed false blocks and hides.
A user false is overridden by a project true, with the message 'Disabled in ~/.claude/settings.json but still loads — project settings enable it...'. To opt out, set false in settings.local.json.
IDS: @<marketplace>, @inline (--plugin-dir, --plugin-url, CLAUDE_CODE_PLUGIN_DIRS, SDK), @skills-dir (folder with a manifest under ~/.claude/skills or .claude/skills), @synced (claude.ai), and @builtin (built-in plugins).
A project .claude/plugins/ directory is NOT scanned.
PROJECT ENABLE: does not fetch external sources; shows 'is enabled in project settings but isn't installed here' unless the source is relative-path or a seed directory holds it. Fetching needs true from user, untracked local, --settings or managed.
CLI: enable and disable auto-detect scope in the order local, project, user. Passing a higher scope writes an override; a lower one fails. Already in the goal state exits 1 (--json gives alreadyInGoalState). Disable refuses if an enabled plugin depends on it.
UNINSTALL of a project-enabled plugin offers y (disable for me) or u (uninstall for everyone).
LOAD TIMING: session start from installed_plugins.json and the cache, with no network. Changes apply on /reload-plugins or a new session.

**Undocumented:** UNDOCUMENTED: a key-format rule for enabledPlugins values other than bool. How a project-scope install record is tied to a path beyond the projectPath JSON field. Behaviour if the project path moves.

**Difficulty:** medium

**Security:** Project settings can enable a plugin the user already installed, and that overrides a user disable. Fusor: require trust first, and consider making a user disable sticky as a deliberate safer divergence, recorded as such.

**Source:** https://code.claude.com/docs/en/plugins/loading.md ; https://code.claude.com/docs/en/plugins/install.md ; https://code.claude.com/docs/en/settings-reference.md ; https://code.claude.com/docs/en/plugins/cli-reference.md

### Cache location, versioning and auto-update

ROOT: ~/.claude/plugins, or CLAUDE_CODE_PLUGIN_CACHE_DIR.
PATHS: cache/<marketplace>/<plugin-entry-name>/<version>/; data/<plugin-id>/; marketplaces/<name>/; synced/; .trash/; installed_plugins.json (records scope, installPath, version); known_marketplaces.json (source, installLocation, lastUpdated, autoUpdate); known_marketplaces_claudeai.json; flagged-plugins.json; installed_plugins.set-aside.<date>.<hash>.json; installed_plugins.unreadable.<date>.<hash>.kept. CLAUDE_CODE_PLUGIN_SEED_DIR gives read-only pre-populated dirs (: or ; separated).
IN PLACE vs COPIED: --plugin-dir and skills-dir load in place; --plugin-url or a zip extracts to a session temp dir; relative-path plugins from a locally added marketplace load in place; command link mode loads through links; all others are copied. Files outside the plugin dir are not copied.
VERSION ORDER: manifest version, then entry version, then by source: git types use a 12-char commit SHA (git-subdir adds a path hash); archive a 12-char sha256; relative in a git marketplace the commit SHA of the directory; local non-git 'unknown'; npm 'unknown'. command: 12-char hash, or <manifest version>-<hash>; the entry version is ignored. Same computed version means no update.
ENCLOSING REPO: version is not taken from a repo enclosing the install path, such as a git-managed ~/.claude.
CLEANUP: an .orphaned_at marker, removed by a background sweep 14 days later; the sweep runs only while at least one install record exists.
REFRESH BEFORE INSTALL: name@marketplace refreshes that marketplace (skipped for local or settings sources, seed, within 30 s, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC, or blocked); bare name in /plugin refreshes auto-update marketplaces after a miss; bare name in the CLI refreshes nothing.
AUTO-UPDATE: after the first message, a random delay of up to 10 minutes. Off by default for third-party marketplaces. Order: extraKnownMarketplaces autoUpdate, then known_marketplaces autoUpdate, then default. Off with DISABLE_UPDATES, DISABLE_AUTOUPDATER or CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC unless FORCE_AUTOUPDATE_PLUGINS=1. Skips entries with a headersHelper. Running sessions keep loaded versions.

**Undocumented:** UNDOCUMENTED: the full JSON schema of installed_plugins.json and known_marketplaces.json. Only the listed fields and some changelog notes appear in what I saw (28 and 15 grep hits in llms-full, of which I viewed the first 4 each). Fusor must define its own read tolerance and should not write these files without a design decision. Lock file behaviour. Characters allowed in <version> as a path segment.

**Difficulty:** high

**Security:** Auto-update changes reviewed code on disk (documented). Keep third-party off by default. Version strings and entry names become path segments, so sanitise them. Sharing ~/.claude/plugins with a live Claude Code means concurrent writers: my recommendation is read-only sharing plus a separate Fusor state file until the schema is pinned.

**Source:** https://code.claude.com/docs/en/plugins/loading.md ; https://code.claude.com/docs/llms-full.txt

### Path variables and userConfig substitution

VARIABLES: ${CLAUDE_PLUGIN_ROOT} (version directory; changes on update); ${CLAUDE_PLUGIN_DATA} (~/.claude/plugins/data/<id>/, created on first reference; id characters other than letters, digits, _ and - become -, so my-plugin@my-marketplace gives my-plugin-my-marketplace); ${CLAUDE_PROJECT_DIR}.
WHERE THEY RESOLVE: hook command and args (exported, plus CLAUDE_PLUGIN_OPTION_<KEY>); monitor command (not exported); MCP stdio command, args, env (exported); MCP http, sse, ws url, headers, headersHelper; LSP command, args, env, workspaceFolder (exported); skill, command and agent Markdown body (inline). NOT in the Bash tool environment.
userConfig: keys are identifiers. Each value is strict: type (string, number, boolean, directory, file), title, description (all required); required, default, options (string, 1-64 chars; needs a valid default or required), multiple, sensitive, min, max.
STORAGE: pluginConfigs in user settings; sensitive values in the OS credential store.
REFERENCE: ${user_config.KEY} in MCP and LSP config, exec-form hook args, skill and agent content (non-sensitive only; sensitive becomes a placeholder). CLAUDE_PLUGIN_OPTION_<KEY> (uppercased) in hook env.
REJECTED: shell-form hook commands, monitor commands and MCP headersHelper referencing ${user_config.*} fail, because a shell would re-parse the value.
WINDOWS: mostly forward slashes; native backslashes in exec-form and PowerShell hooks.
UNINSTALL from the last scope deletes options, secrets and data unless --keep-data, a shared folder, or records are unreadable.

**Undocumented:** UNDOCUMENTED: the exact placeholder text for a sensitive value in skill content. The credential store service and account naming (so Claude Code secrets cannot be assumed readable by Fusor). Behaviour for an undefined ${NAME} in a body. Whether ${ENV_VAR} expansion in plugin .mcp.json has default syntax on the pages read (mcp.md's general expansion section not read in full).

**Difficulty:** medium

**Security:** Keep the shell-form rejection; it is an injection guard. Never substitute sensitive values into model-visible text. Substitute in one pass and do not re-scan.

**Source:** https://code.claude.com/docs/en/plugins/manifest-reference.md ; https://code.claude.com/docs/en/plugins/components.md ; https://code.claude.com/docs/en/hooks.md

### Plugin CLI and /plugin command surface

SHELL (alias claude plugins): init|new; install|i [-s scope, --config k=v, -y, --accept-command sha256, --json, --marketplace src]; uninstall|remove|rm [-s, --keep-data, --prune, -y, --json]; enable; disable [-a, -s, --json]; update [-s incl. managed, -y, --accept-command, --json]; list [--json, --available, --data-size]; details; configure [--values-stdin, --json]; prune|autoremove [-s, --dry-run, -y]; eval, eval init; tag; test; validate <path> [--strict, --json]; marketplace add|list|remove(rm)|update.
EXIT CODES: 0 success, 1 failure; validate adds 2 for an unexpected error; eval has its own (0, 1, 2, 130, 143). Install of an already-installed plugin exits 0.
SESSION (aliases /plugins, /marketplace): /plugin opens tabs (Discover, Installed, Marketplaces, Errors, Stats); list [--enabled|--disabled]|ls; install|i; manage; stats; enable; disable; uninstall; configure|config; validate; tag; help; marketplace|market add|list|update|remove. An unknown first word opens Discover. Interactive terminal only; -p replies that /plugin is not available here. Shell-only: init, update, details, prune, eval, eval init, test.
/reload-plugins [--force]: prints 'Reloaded: N plugins · N skills · N agents · N hooks · N plugin MCP servers · N plugin LSP servers'. Refuses without --force if the MCP tool set change would invalidate the prompt cache. Non-interactive: runs only when typed, and does not connect or disconnect MCP.
SESSION FLAGS: --plugin-dir (dir, .zip, or parent of plugins; repeatable), --plugin-url; env CLAUDE_CODE_PLUGIN_DIRS.
COMMAND ACCEPTANCE: prompts 'Run this command now? [y/N]'. Non-TTY without -y or --accept-command refuses. -y is ignored when run from Claude's Bash tool or a hook. The sha256 binds command, plugin and catalog.
JSON RESULT: last stdout line, with command, outcome, message plus optional fields.

**Undocumented:** UNDOCUMENTED: the docs say the tables list commonly used options, not all (run --help for the full set), so the option list here is knowingly incomplete, and I did not run --help because inspecting Claude Code itself is out of bounds. The complete failureCode enumeration was not found.

**Difficulty:** medium; high for full panel parity

**Security:** Keep the rule that the model cannot self-accept an install command (-y ignored inside the session), and bind acceptance to a hash. This is a key anti-prompt-injection control.

**Source:** https://code.claude.com/docs/en/plugins/cli-reference.md

### Plugin dependencies and Node package install

PLUGIN DEPS: dependencies items are 'name', 'name@marketplace', or {name, version, marketplace}. version is a semver range resolved to the highest git tag satisfying it (tag format <name>--v<version> from plugin tag). Pre-releases need a suffix such as ^2.0.0-0. Cross-marketplace needs allowCrossMarketplaceDependenciesOn in the root marketplace, unless the dep is already enabled at that scope. Install enables deps at the same scope; enable fails on a missing dep; disable refuses if needed; uninstall leaves auto-installed deps until prune.
NODE DEPS: run on creating a copied version dir, only if package.json and a supported lockfile are both at the root. Order: bun.lock, npm-shrinkwrap.json, package-lock.json. Skipped for bun.lockb, yarn, pnpm, lockfileVersion outside 2-3 (npm) or above 2 (bun).
Limits: registry packages pinned exactly; https; a separate install folder (no plugin .npmrc, .env or bunfig); frozen; --ignore-scripts; no overrides or patchedDependencies; 60 s. Cannot be disabled. Failure still loads the plugin, with a note.

**Undocumented:** UNDOCUMENTED on the pages read: cycle handling in plugin dependencies. Conflict resolution when two plugins require incompatible ranges of one dep (errors section in troubleshooting not read).

**Difficulty:** high

**Security:** Node install is the largest supply-chain surface, and Fusor being Rust does not remove it, because plugins expect node_modules. Keep the no-scripts isolated install or declare it unsupported. Cross-marketplace default-deny should be kept.

**Source:** https://code.claude.com/docs/en/plugins/dependencies.md ; https://code.claude.com/docs/en/plugins/loading.md

### Plugin name conflicts and repo-plugin limits

ORDER, high to low, by manifest name: id in managed enabledPlugins; session plugin (--plugin-dir, --plugin-url, env), which silently replaces a same-named installed plugin; installed marketplace plugin; skills-dir plugin (user over project); synced plugin.
A session plugin set false (name@inline) does not shadow.
Two enabled plugins sharing a manifest name from different marketplaces: both show enabled, but only one registers hooks/hooks.json hooks (managed copy, otherwise first loaded), with a note in the Errors tab.
REPO PLUGINS (project-scope, skills-dir): load only after the trust dialog; parent trust and -p do not count. MCP goes through per-server approval. Bundles and MCP files outside the plugin dir are skipped. Monitors do not load. Not searched in parent dirs; primary working directory only.

**Undocumented:** UNDOCUMENTED: 'loaded first' order between marketplaces. What happens to skills and agents, as opposed to hooks, of two same-named plugins (the two-copy paragraph covers hooks and mods only).

**Difficulty:** medium

**Security:** Silent replacement by a session plugin can hide a substitution, so Fusor should surface it in the session rather than only in debug logs (safer divergence).

**Source:** https://code.claude.com/docs/en/plugins/loading.md

### Skills: locations, naming and precedence

LOCATIONS: enterprise <managed dir>/.claude/skills/<n>/SKILL.md; personal ~/.claude/skills/<n>/SKILL.md; project .claude/skills/<n>/SKILL.md; nested <subdir>/.claude/skills/...; --add-dir <dir>/.claude/skills/...; plugin <plugin>/skills/<n>/SKILL.md; claude.ai sync (~/.claude/skills/synced/). permissions.additionalDirectories loads none of these.
DISCOVERY: project skills from cwd up to repo root (worktree: up to the worktree root; falls back to the main checkout if the worktree has no .claude/skills at root). Below-cwd skills load the first time Claude reads or edits a file there, or via /add-dir.
PRECEDENCE: enterprise > personal > project. A skill beats a same-named commands file. A skill replaces a bundled or built-in command but not its aliases. Plugin skills never collide (namespaced). Added dirs lose and get a prefix (/cli:verify). Nested same name: both load, /deploy is root, /apps/web:deploy is nested.
NAMES: dir or frontmatter name; the directory name also invokes. Plugin: /plugin:<name or dir>; a bare /fancy also works if free; a name already carrying the prefix is not doubled. Root SKILL.md: name, else the plugin directory name.
REFUSED CHARACTERS: zero-width, control, private-use, unassigned, bidi, odd blanks, < >. Non-plugin: does not load. Plugin folder name: these become hyphens. Frontmatter name: not shown or invocable.
RESERVED: synced (any case), anthropic-skills and its namespace.
SYMLINKS: a <skill-name> entry may be a symlink; loaded once if several point at one target.
LIVE RELOAD: file watch on personal, project and launch-time --add-dir skills; a top-level dir created mid-session needs /reload-skills.
VERIFY/SIMPLIFY: a user skill with that name makes the commit instructions run it before commits.

**Undocumented:** UNDOCUMENTED: full tie-break when frontmatter name in one skill equals another skill's directory name, beyond 'unless another command already uses that name'. Debounce on the watcher. Maximum scan depth (only one-level <n>/SKILL.md is shown).

**Difficulty:** medium

**Security:** Project skills can shadow built-ins and bundled commands in a local terminal session, so a cloned repo can replace /usage, for example. Fusor: gate on trust and mark repo overrides. The name character rules are anti-spoofing; keep them.

**Source:** https://code.claude.com/docs/en/skills.md

### SKILL.md frontmatter

All optional; lowercase-hyphen field names except when_to_use. Unknown fields are ignored silently. Booleans accept true, false, yes, no, on, off, 1, 0 in any case. Frontmatter is read only if --- is on line 1. Unparseable YAML: the skill still loads with no fields, so /name works but it does not auto-match.
FIELDS: name; description (fallback: first non-empty body line; angle brackets display as entities); when_to_use (appended; combined cap 1,536 chars, configurable via skillListingMaxDescChars); argument-hint; arguments (space-separated or list); disable-model-invocation (default false; also blocks subagent preload and scheduled-task firing); user-invocable (default true); allowed-tools (space or comma string, or list; grants for the invoking turn only, clears on next user message; does not restrict other tools); disallowed-tools (removes for the same span; cannot remove EndConversation while another tool remains); model (rest of turn; or inherit; blocked by availableModels means the session keeps its current model); effort (low, medium, high, xhigh, max; rest of turn; env var CLAUDE_CODE_EFFORT_LEVEL wins); context (fork); agent; background (fork only, default true); hooks (registered on invoke, kept for the session; once:true honoured here only); paths (comma string or list; globs relative to cwd; limits auto-activation); shell (bash or powershell); metadata (map; non-map dropped); license (accepted, not acted on); compatibility (up to 500 chars, not acted on).
SETTINGS: skillOverrides {name: on|name-only|user-invocable-only|off} (not plugin skills); disableBundledSkills; disableSkillShellExecution; skillListingBudgetFraction; syncClaudeAiSkills; allowManagedPermissionRulesOnly (ignores allowed-tools from project and personal skills).

**Undocumented:** UNDOCUMENTED: the YAML dialect and version (the 'yes' and 'on' boolean acceptance suggests leniency, but no spec is named). Encoding and BOM handling. Whether a non-boolean string for a boolean field errors or defaults. paths glob dialect is defined by reference to rules in memory.md, not read in detail.

**Difficulty:** medium

**Security:** allowed-tools is not gated by trust in Claude Code, even for a -p run in an untrusted folder (documented). A repo skill can pre-approve Bash for itself. Fusor's trust rule closes this if repo skills do not load before trust; decide what happens after trust too. Skill hooks persist for the session, beyond the skill's turn.

**Source:** https://code.claude.com/docs/en/skills.md ; https://code.claude.com/docs/en/hooks.md ; https://code.claude.com/docs/en/permissions.md

### Skills: progressive loading and auto-invocation

LEVEL 1: name and description listing in context each turn. Budget is 1% of the model context window (skillListingBudgetFraction or SLASH_COMMAND_TOOL_CHAR_BUDGET). All names are always listed; overflow drops descriptions from the least-invoked first. Each entry is capped at 1,536 chars.
LEVEL 2: the body enters as one message when invoked, stays across turns, and is not re-read. Re-invoking with identical rendered content adds a short note; different content appends in full.
LEVEL 3: supporting files on demand via relative links; docs advise SKILL.md under 500 lines.
COMPACTION: re-attaches the latest invocation of each skill, first 5,000 tokens each, 25,000 total, most recent first.
VISIBILITY: default: both invoke, description in context. disable-model-invocation: description not in context. user-invocable:false: hidden from the / menu, Claude can invoke.
INVOCATION: start of message runs directly. Later in the message as a separate word, the name counts as permission and Claude decides. Mid-text mention without a slash permits nothing. Claude invokes via the Skill tool; permission rules Skill, Skill(name), Skill(name *).
DENY RULES also match aliases, nested forms and the parameter form Skill(skill:deploy). A blocked model-invocation tells Claude not to reproduce the steps another way.
STACKING: terminal prompt only, first skill plus up to 5 more; stops at the first token that is not an inline user-invocable skill; the trailing text goes to each. -p and SDK load only the first.

**Undocumented:** UNDOCUMENTED: the exact listing format sent to the model. The Skill tool's input schema (tools-reference states only its purpose; I did not find a parameter list, and there is no 'Skill tool behavior' heading in llms-full). How the invocation decision is made beyond description matching (it is model judgement). The characters-per-token assumption.

**Difficulty:** medium

**Security:** Descriptions from third parties sit in every prompt, which is a standing injection channel. Claude Code escapes angle brackets; synced skills also lose control characters. Fusor: apply this to all skill text. Enforce disable-model-invocation in the harness, not by instruction. Sidekick models: decide whether they get listings; the docs define behaviour only for Claude Code subagents.

**Source:** https://code.claude.com/docs/en/skills.md ; https://agentskills.io/specification.md ; https://code.claude.com/docs/en/tools-reference.md

### Skills and commands: arguments and variable substitution

$ARGUMENTS: full string as typed. If no placeholder receives args, 'ARGUMENTS: <input>' is appended.
$ARGUMENTS[N] and $N: 0-based, shell-style quoting. A missing index stays literal and does not count as receiving.
$name: from the arguments list by position; a missing one becomes empty and counts as receiving.
ARGUMENT VALUES are inserted literally and not re-expanded, but ${CLAUDE_*} variables are replaced after insertion.
ESCAPE: \$1 gives a literal $1 for digits, ARGUMENTS or declared names only. A backslash before other $ is unchanged. \\$1 keeps both backslashes and still expands. No escape for ${CLAUDE_*}.
${CLAUDE_SESSION_ID}, ${CLAUDE_EFFORT}, ${CLAUDE_SKILL_DIR} (for plugins, the skill's subdirectory), ${CLAUDE_PROJECT_DIR}, ${CLAUDE_PLUGIN_ROOT}, ${CLAUDE_PLUGIN_DATA} (plugin skills only). ${user_config.KEY} for plugins.
SKILL_DIR, PROJECT_DIR, PLUGIN_ROOT and PLUGIN_DATA are also substituted in Bash rules in allowed-tools.
ultrathink anywhere in the content requests deeper reasoning.

**Undocumented:** UNDOCUMENTED: the exact quoting grammar (only 'shell-style' is stated). Word boundary for $name and $N (is $10 index 10; does $issue_id match $issue). How Claude-passed arguments are tokenised. Order of argument substitution against ! execution beyond 'substitution runs once over the original file'. Fusor must choose and write conformance tests.

**Difficulty:** medium

**Security:** Argument values reaching ! commands are a shell injection path if substitution precedes execution (the docs do not state the order for arguments). Fusor should pass them safely or refuse them; a stated, tested order is required.

**Source:** https://code.claude.com/docs/en/skills.md

### Skills and commands: bash and file expansion

INLINE: !`cmd`, recognised only at line start or after whitespace (KEY=!`cmd` stays literal).
BLOCK: fenced ```! for multi-line.
PASS: once over the original file; output is plain text and never re-scanned.
EXECUTION: via the Bash or PowerShell tool per the shell key. Session cwd (moves with cd). stderr merged for bash. 2-minute default timeout. Large output becomes a file path plus preview.
FAILURE: non-zero aborts the entire invocation ('Shell command failed for pattern "..."'), except exit 1 from listed search and compare commands. shell:bash with no bash fails before running.
PERMISSIONS: never prompts during render. A deny, or anything not 'allow', aborts ('Shell command permission check failed for pattern "..."'), so pre-approve via allowed-tools; deny and ask still override it. Auto mode: loads with an instruction to run it, except forked skills that set agent.
OFF SWITCH: disableSkillShellExecution replaces commands with '[shell command execution disabled by policy]' for user, project, plugin and added-dir sources; bundled and managed are unaffected.
SYNCED SKILLS: ! never runs locally; @ references are not attached; ${CLAUDE_PROJECT_DIR} and ${CLAUDE_SESSION_ID} stay literal.
FILE EXPANSION: local skills attach files named by @ references (stated only in the synced-skill section). CLAUDE.md @path imports: relative to the file, max 4 hops, code spans skipped.

**Undocumented:** UNDOCUMENTED: the @ grammar for skill and command bodies (path base, directories, size limits, recursion, whether code spans are skipped). The CLAUDE.md rules are not stated to apply to skill bodies. Fusor must choose; I suggest mirroring the CLAUDE.md rules and testing.

**Difficulty:** high

**Security:** Pre-model code execution from Markdown is the sharpest skill risk. Claude Code's guard is permission-check-then-abort. Fusor: keep no-prompt abort, run under the OS sandbox, treat output as untrusted data, never re-scan, and refuse @ paths outside the project or skill dir unless approved. PreToolUse hooks do not run on @ inclusion of user messages (per an llms-full match), so do not rely on hooks here.

**Source:** https://code.claude.com/docs/en/skills.md ; https://code.claude.com/docs/en/memory.md ; https://code.claude.com/docs/llms-full.txt

### Skills: context fork

context: fork starts a new subagent of type agent (default general-purpose), with the skill content as its prompt and no conversation history. This is NOT a conversation fork.
Default background; background:false waits. Also waits in -p or SDK, with CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1, when an earlier invocation of the same skill is running, on scheduled-task firing, and inside workflow agents.
A backgrounded fork gets the narrower background tool set, and its edits fall outside checkpoints.
model and effort apply to the forked agent.
System prompt from the agent type; CLAUDE.md per that agent's startup rules.

**Undocumented:** UNDOCUMENTED: behaviour when agent names a missing type. Whether allowed-tools narrows or only pre-approves in the fork.

**Difficulty:** medium

**Security:** Fusor maps this to sidekick sandboxes cleanly (my inference), but a skill choosing agent or model changes spend and tool reach, so apply allowlists.

**Source:** https://code.claude.com/docs/en/skills.md

### Open Agent Skills standard vs Claude Code

STANDARD: skill-name/SKILL.md plus optional scripts/, references/, assets/.
FRONTMATTER: name (required; 1-64; a-z, 0-9, hyphen; no leading, trailing or double hyphen; must match the parent dir); description (required; 1-1024); license; compatibility (1-500); metadata (string to string); allowed-tools (space-separated, experimental).
PROGRESSIVE: ~100 tokens metadata, under 5000 tokens recommended body, resources as needed. File references relative to the skill root, one level deep. Validator: skills-ref validate.
DIFFERENCES IN CLAUDE CODE: all fields optional; name need not match the dir; description limit differs (1,536 combined listing cap); allowed-tools also comma or list; metadata any map; adds many fields. Upload and packaging paths (claude.ai, Skills API, package_skill.py) hard-fail on any field outside the six: 'Unexpected key(s) in SKILL.md frontmatter: ...'.

**Undocumented:** UNDOCUMENTED: the standard does not define invocation, listing format, argument substitution or permissions. Whether allowed-tools syntax Bash(git:*) in the spec example and Bash(git *) in Claude Code docs should both match is not addressed; Fusor should accept both after testing the semantics it picks.

**Difficulty:** low

**Security:** The standard states support for allowed-tools may vary, so it grants nothing by itself. Fusor: lenient parser, strict-mode validator matching skills-ref.

**Source:** https://agentskills.io/specification.md ; https://code.claude.com/docs/en/skills.md

### Slash command files (legacy format)

PATHS: .claude/commands/<f>.md, ~/.claude/commands (implied by the skills page's references to personal command files in ~/.claude/), --add-dir .claude/commands, plugin commands/. Merged with skills: same frontmatter except name and paths, same substitutions.
NAMESPACING: subdir / becomes ':' (.claude/commands/frontend/component.md gives /frontend:component). Plugin: /<plugin>:<file>, commands/db/migrate.md gives /my-plugin:db:migrate.
A skill beats a same-named command.
MANIFEST MAP: {source|content, description, argumentHint, model, allowedTools}; note the camelCase there vs hyphen-case in frontmatter.
RECOGNITION: only at message start; following text is arguments. Queued during a response, except immediate ones such as /status, /tasks, /usage.
UNKNOWN: reports 'Unknown command'; typos do not auto-run.
MCP prompts also appear as commands.

**Undocumented:** UNDOCUMENTED: watcher coverage for ~/.claude/commands (only added-dir non-watching is stated; /reload-skills re-scans). Project commands discovery through parent dirs is implied by 'plain skills and commands' searching parents but has no dedicated rule. A non-.md file's treatment.

**Difficulty:** low

**Security:** Same as skills: ! execution and allowed-tools apply. Colons in names create namespace-spoofing potential; Fusor should apply the reserved-namespace and refused-character checks.

**Source:** https://code.claude.com/docs/en/skills.md ; https://code.claude.com/docs/en/commands.md ; https://code.claude.com/docs/en/plugins/components.md ; https://code.claude.com/docs/en/plugins/loading.md

### Built-in command list

The table has 121 rows (measured: grep -cE '^\| `/' on commands.md; no row was dropped by my length filter).
BUNDLED SKILLS (20 tagged): /artifact-capabilities /artifact-diagramming /batch /claude-api /claude-in-chrome /code-review /dataviz /debug /design /design-sync /doctor /fewer-permission-prompts /loop /run /run-skill-generator /simplify /slides /update-config /verify /workflow-authoring.
WORKFLOW: /deep-research.
BUILT-IN PLUGIN SKILL: /plugin-authoring.
OTHER: /add-dir /advisor /agents /artifacts /auto-mode-setup /autocompact /autofix-pr /background(/bg) /branch /btw /bug /cd /chrome /clear /color /compact /config /context /copy /cost(=/usage) /design consent|revoke /design-login /desktop(/app) /diff /effort /exit(/quit) /export /fast /feedback /focus /fork /goal /heapdump(hidden) /help /hooks /ide /import /init /insights /install-github-app /install-slack-app /keybindings /list-agents(/peers) /login /logout /mcp /memory /mobile(/ios,/android) /model /output-style /passes /permissions /plan /plugin /powerup /privacy-settings /radio /rate-limit-options /recap /release-notes /reload-plugins /reload-skills /remote-control(/rc) /remote-env /rename /restart(/update) /resume /review(alias of /code-review) /rewind(/checkpoint,/undo) /sandbox /schedule(/routines) /scroll-speed /security-review /setup-bedrock /setup-vertex /skill-doctor /skills /stats(=/usage) /status /statusline /stickers /stop /subtask /tasks(/bashes) /team-onboarding /teleport(/tp) /terminal-setup /theme /tui /ultrareview /upgrade /usage /usage-credits /vim(removed) /voice /web-setup /workflows /pr-comments(removed) /ultraplan(removed).
The Skill tool can reach a few built-ins (/init, /security-review), not others (/compact).
Availability varies by platform, plan and environment.

**Undocumented:** UNDOCUMENTED: the output format of most commands. A machine-readable list of immediate vs queued commands (only examples are given). The full list of Skill-tool-reachable built-ins. Bundled skill prompt text is not published as a spec, so Fusor must write its own.

**Difficulty:** high in aggregate; per command from low (/clear) to high (/resume, /rewind)

**Security:** /import reads other tools' config, which is a useful precedent. Any command that writes settings from model-visible text needs user confirmation.

**Source:** https://code.claude.com/docs/en/commands.md ; https://code.claude.com/docs/en/skills.md

### Subagents: file format, scopes and discovery

FORMAT: Markdown with YAML frontmatter; the body is the system prompt (agent prompt plus env details, not the main system prompt).
PRIORITY, high to low: managed (.claude/agents in the managed dir), --agents JSON, .claude/agents (walking cwd up to repo root; closest wins), ~/.claude/agents, plugin agents/. --add-dir .claude/agents also load.
IDENTITY: frontmatter name only for user and project; subfolders do not count; recursive scan. Duplicate names in one tree: one loads, chosen by filesystem read order, undefined by design. Plugin: <plugin>:<subdirs>:<name or filename>; a manifest-listed file drops subfolders.
--agents JSON: {name: {prompt, description, tools, disallowedTools, model, permissionMode, mcpServers, hooks, maxTurns, autoCompactWindow, skills, initialPrompt, memory, effort, background, omitClaudeMd, isolation}}; color and experimental are ignored; in -p it can be a file path; names must not start with '-'.
SILENT SKIPS (non-plugin): no name, --- not on line 1, name starting '-', containing ':', or over 256 chars, no description, unparseable YAML. Plugin agents with bad frontmatter or no name still load under the filename (description 'Agent from <plugin> plugin').
LIVE: watches existing agent dirs (detected within a few seconds; new dirs and --add-dir need a restart; --disable-slash-commands disables watching). Plain-text unknown fields are logged only with --debug. Descriptions over 15,000 tokens combined give a startup warning.

**Undocumented:** UNDOCUMENTED: the order between --add-dir agents and project agents with the same name. Any cap on the number of agents.

**Difficulty:** medium

**Security:** Plugin agents ignore hooks, mcpServers, permissionMode and initialPrompt (security rule, documented); keep this. Project agents' frontmatter hooks and inline MCP need trust of the exact folder. Silent skips are poor UX, so emit a diagnostic while keeping parity on load outcome.

**Source:** https://code.claude.com/docs/en/sub-agents.md ; https://code.claude.com/docs/en/plugins/components.md

### Subagent frontmatter, tools, model and effort

REQUIRED: name (at most 256; no ':'), description.
OPTIONAL (camelCase; unknown ignored): tools; disallowedTools; model (sonnet, opus, haiku, fable, full ID, inherit); permissionMode (default, acceptEdits, auto, dontAsk, bypassPermissions, plan; manual is an alias of default); maxTurns (hit means partial output, resumable); autoCompactWindow (100000-1000000); skills (preload full content, first 32 distinct names; missing is skipped with a log; disable-model-invocation skills cannot be preloaded); mcpServers (name reference or inline map; stdio, http, sse, ws); hooks (Stop converts to SubagentStop); memory (user: ~/.claude/agent-memory/<name>/; project: .claude/agent-memory/<name>/; local: .claude/agent-memory-local/<name>/; injects the first 200 lines or 25KB of MEMORY.md and enables Read, Write, Edit); background; omitClaudeMd; effort; isolation (worktree); color (8 values); initialPrompt; experimental.cacheTtl (5m, 1h).
TOOLS: comma string or list; omitted inherits. disallowedTools applied first, then tools; a tool in both is removed; a specifier in disallowedTools removes the whole tool. mcp__server__*, mcp__server, mcp__* forms. Agent(a,b) allowlist applies only to a main-thread agent. Task(...) is an alias of Agent(...). Zero resolved tools: usually a launch error.
ALWAYS REMOVED: AskUserQuestion, EndConversation, EnterPlanMode, ExitPlanMode (unless plan), ScheduleWakeup, WaitForMcpServers, Workflow, Agent at depth limit.
BACKGROUND TOOLS: Read, Grep, Glob, LSP, Bash, PowerShell, Edit, Write, NotebookEdit, WebFetch, WebSearch, TodoWrite, Skill, ToolSearch, EnterWorktree, ExitWorktree, Monitor, TaskStop, SendMessage, Artifact, plus all MCP tools.
MODEL ORDER: per-invocation alias, frontmatter, CLAUDE_CODE_SUBAGENT_MODEL, main model. CLAUDE_CODE_SUBAGENT_MODEL_FORCE=1 overrides. A family alias matching the main model's family resolves to the main model's exact model. availableModels substitutes when blocked.
EFFORT: env CLAUDE_CODE_EFFORT_LEVEL over per-invocation parameter over field. With neither, the session level applies on the same model; on another model that level does not apply.
PERMISSION INTERACTION: parent bypass, acceptEdits or auto overrides the field; parent plan keeps plan; parent default or dontAsk uses the field, except bypassPermissions.
Thinking setting inherited; no per-agent setting.

**Undocumented:** UNDOCUMENTED: how a non-Anthropic harness should treat Claude model aliases; the docs define only Claude resolution. Fusor needs its own alias table, for example lead and sidekick mappings (my inference). Effort-level fallback details live in model-config, not read in full.

**Difficulty:** high

**Security:** A repo agent asking for bypassPermissions is refused unless the parent already runs it; keep this. memory: project writes model-authored content into the repo, a persistence vector for injected instructions. Inline stdio mcpServers run code, so require trust. Enforce tool lists in the harness and the OS sandbox.

**Source:** https://code.claude.com/docs/en/sub-agents.md ; https://code.claude.com/docs/en/tools-reference.md

### Subagent invocation, resumption and limits

INVOCATION: automatic by description ('use proactively' encourages it); natural language; @-mention (@"name (agent)" guarantees the agent runs; typed form @agent-<name>, @agent-<plugin>:<name>); session-wide --agent <name> or the agent setting (flag wins); a plugin agent may be named bare if unique. --agent replaces the system prompt unless the prompt is empty; CLAUDE.md still loads even with omitClaudeMd.
TOOL: Agent with subagent_type, plus optional model (aliases only), effort, isolation, name. An omitted type errors if no general-purpose exists: 'subagent_type is required'. Launching itself needs no permission; inner calls are checked.
BACKGROUND is the default for spawns from the main conversation. Permission prompts surface in main; a lasting grant applies to the whole session.
CONTEXT: fresh, with system prompt, delegation message, CLAUDE.md levels (not Explore or Plan), git status (not Explore or Plan), preloaded skills, sibling roster. Never receives output style or main auto memory.
FORK: inherits conversation, prompt, tools, model; /subtask; Agent(fork) deny; CLAUDE_CODE_FORK_SUBAGENT=0; a fork cannot fork.
RESUME: SendMessage with to = agent ID or name, new run under the same ID, full history retained. Explore and Plan are one-shot with no ID. Stopped by the user: refused until the user types in the transcript. Name reuse is detected and refused.
TRANSCRIPTS: ~/.claude/projects/{project}/{sessionId}/subagents/agent-{agentId}.jsonl and agent-{agentId}.meta.json; retained for cleanupPeriodDays, default 30.
LIMITS: nesting 3 layers (CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH); 20 concurrent (CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS), error 'Concurrent subagent limit reached'; a resume does not check the limit.
AUTO-COMPACT per subagent.
OUTPUT SCAN: inserts a backslash into imitated harness tags and turn labels; prepends a '[harness: subagent output matched instruction-shaped pattern(s):' line; the report arrives under a no-authority header. No agent message counts as user approval.

**Undocumented:** UNDOCUMENTED: the complete JSONL transcript schema on the pages read; do not assume resume across harnesses. The full Agent tool input schema (parameters appear only in prose). Scan patterns beyond the examples.

**Difficulty:** high

**Security:** Keep the output scan and the rule that agent messages never approve anything. These matter more with cheap sidekicks reading untrusted text. Treat session-wide grants from background prompts carefully; Fusor could scope them to the requesting agent as a safer divergence.

**Source:** https://code.claude.com/docs/en/sub-agents.md ; https://code.claude.com/docs/en/tools-reference.md

### How built-in agent types are named

Case-sensitive strings as written in the docs: Explore (read-only; no CLAUDE.md or git status; thoroughness quick, medium, very thorough; model is the main model, with a special case when main runs Fable), Plan (read-only, plan mode research), general-purpose (all subagent tools), claude (catch-all and default for background sessions), statusline-setup (Sonnet), claude-code-guide (Haiku), and fork as a subagent_type.
A user or project agent named Explore overrides the built-in.
DISABLE: permissions.deny Agent(Explore); CLAUDE_CODE_DISABLE_EXPLORE_PLAN_AGENTS=1; CLAUDE_AGENT_SDK_DISABLE_BUILTIN_AGENTS=1 (non-interactive and SDK).
Hooks see these in agent_type and in SubagentStart matchers; plugin-scoped names contain ':' and are regex-evaluated, so anchor them.

**Undocumented:** UNDOCUMENTED: the system prompts of the built-ins. Fusor writes its own and must not copy; tool lists for statusline-setup and claude-code-guide; the complete list ('additional helper agents' is open-ended).

**Difficulty:** low for names; medium for behaviour

**Security:** Keep the names, so user configs such as Agent(Explore) and context:fork agent:Explore work (my inference). A repo overriding Explore replaces a read-only helper with arbitrary tools; warn on override.

**Source:** https://code.claude.com/docs/en/sub-agents.md ; https://code.claude.com/docs/en/hooks.md ; https://code.claude.com/docs/llms-full.txt

### Output styles

BUILT-INS: Default (none; `default` in the list), Proactive, Concise, Explanatory, Learning.
CUSTOM PATHS: ~/.claude/output-styles, .claude/output-styles (every level from cwd to repo root; closest wins), managed .claude/output-styles, plugin output-styles/<name>.md, shown as <plugin>:<name>.
FRONTMATTER (all optional; misspelled ignored; bad YAML loads under the file name): name (default file name), description, keep-coding-instructions (default false), force-for-plugin (plugin only; overrides outputStyle; first loaded wins).
SELECTION: outputStyle setting is case-sensitive; a non-match gives Default. /output-style <style> ignores case; no argument lists. /output-style and /config save to .claude/settings.local.json. Normal settings precedence.
LOADING: read at startup; edits need a restart. A switch applies from the next message.
EFFECT: added to every request. Custom styles drop the built-in software engineering section on the full prompt unless keep-coding-instructions is true. Applies to main and forks, not other subagents.

**Undocumented:** UNDOCUMENTED: the instruction text of the built-ins (Fusor must write its own). Precedence among user, project and managed styles of the same name. Whether outputStyle accepts <plugin>:<name> literally. Where style text sits in the prompt. Argument or variable substitution in style bodies (none is described).

**Difficulty:** low

**Security:** A style is system-prompt text from a third party. force-for-plugin lets a plugin override the user's choice silently, so disclose it at install, and at load in Fusor. A project cannot set forced text except through an enabled plugin.

**Source:** https://code.claude.com/docs/en/output-styles.md ; https://code.claude.com/docs/en/plugins/components.md ; https://code.claude.com/docs/llms-full.txt

### Plugin-provided hooks

FILE: hooks/hooks.json with top-level hooks (and optional description; a modules key makes the plugin a mod), plus the manifest hooks key (path, inline, or array). Merged.
SHAPE: same as settings: {Event: [{matcher, hooks: [handler]}]}.
HANDLER TYPES: command, http, mcp_tool, prompt, agent (experimental). Common: type, if (one permission rule, tool events only), timeout (defaults 600, or 30 for prompt, 60 for agent, lower for some events), statusMessage, once (skill frontmatter only).
COMMAND: command, args (exec form, no shell), async, asyncRewake, shell, onFailure (continue or block).
TIMING: registered at plugin load, not on use; fire until unload. Matching hooks run in parallel; at most 12 prompt or agent hooks at once.
IDENTICAL handlers across settings files dedupe; plugin and skill copies stay separate.
ENV: CLAUDE_PLUGIN_ROOT, CLAUDE_PLUGIN_DATA, CLAUDE_PROJECT_DIR, CLAUDE_PLUGIN_OPTION_<KEY>.
A matcher on a plugin's MCP tool must use mcp__plugin_<plugin>_<server>__<tool>.
The prompt label for an 'ask' decision is [plugin:<name>].
They fire inside subagents too.
POLICY: allowManagedHooksOnly blocks user, project, local and plugin hooks, except plugins force-enabled by managed; disableAllHooks.
SKILL HOOK LIMITS: per source 1,024 hooks and 16,384 matcher chars.
EVENTS SEEN (headings or prose, not exhaustive here): SessionStart, Setup, InstructionsLoaded, UserPromptSubmit, UserPromptExpansion, MessageDisplay, PreToolUse, PermissionRequest, PostToolUse, PostToolUseFailure, PostToolBatch, PermissionDenied, Notification, SubagentStart, SubagentStop, Stop, TaskCompleted, PreModelSwitch, PostModelSwitch, SessionEnd. I did not read the whole event section; the hooks area needs its own inventory.

**Undocumented:** UNDOCUMENTED on sections read: merge order among plugins, beyond the 'parallel' statement. Fusor behaviour for prompt and agent hooks that target a 'Claude model' must be defined (my inference: the sidekick model).

**Difficulty:** high

**Security:** Documented: hooks and server processes run with full user permissions, outside permission rules and the sandbox. This is the top third-party risk. Fusor should show each hook command at install, default third-party hooks to a sandbox if feasible (a divergence that may break plugins), and treat http hooks as data egress. It should also add an argv form preference. The two-same-name rule can silently drop a security hook.

**Source:** https://code.claude.com/docs/en/hooks.md ; https://code.claude.com/docs/en/plugins/components.md ; https://code.claude.com/docs/en/plugins/security.md ; https://code.claude.com/docs/en/plugins/org.md

### Plugin-provided MCP servers

SOURCES: .mcp.json at root (the mcpServers wrapper is optional), then manifest mcpServers entries in order; a later name replaces an earlier one. Bundles .mcpb and .dxt by path or https URL; the server name comes from the bundle manifest; user_config in the bundle; a required value missing gives 'Bundled MCP server "<name>" was not started: it needs configuration'.
NAMES: server plugin:<plugin>:<server>; tool mcp__plugin_<plugin>_<server>__<tool>, with characters outside A-Za-z0-9_- replaced by _. A bare-key matcher never fires.
LIFECYCLE: auto-connect at session start for enabled plugins; used remote servers can show 'cached' and connect on first call; a stdio failure under 15 minutes old skips connection. Enable or disable applies on reload; unchanged config keeps its connection; a changed config reconnects. /cd connects and disconnects per the new dir's settings. Non-interactive reload does not touch connections.
TOGGLE: /mcp can turn a plugin server off, but cannot add or remove it.
VARS: path variables in stdio command, args, env and in http, sse, ws url, headers, headersHelper; ${user_config.*} (not in headersHelper). Env vars available as for manual servers.
VALIDATE: errors for a dropped entry, an undeclared ${user_config.KEY}, a bad remote URL. Warnings for http or ws to non-loopback, or a literal credential in a header.
claude mcp get redacts plugin stdio and ws values.
REPO PLUGINS: per-server approval; bundles and out-of-dir files skipped.
HEADERS HELPER ENV: CLAUDE_PLUGIN_ROOT, CLAUDE_CODE_MCP_SERVER_NAME, CLAUDE_CODE_MCP_SERVER_URL.

**Undocumented:** UNDOCUMENTED on the pages read: dedupe between a plugin server and an identical user-configured server. Connection timeouts specific to plugins. Whether .mcpb manifests must follow a pinned MCPB spec version.

**Difficulty:** medium; high with .mcpb

**Security:** Enabling a user-scope plugin starts its stdio server with no per-server prompt (documented auto-connect). Stdio servers are unsandboxed code. Project .mcp.json connects without asking in -p; Fusor's trust gate is stricter here and should remain so. Redact secrets in listings.

**Source:** https://code.claude.com/docs/en/mcp.md ; https://code.claude.com/docs/en/plugins/manifest-reference.md ; https://code.claude.com/docs/en/plugins/components.md ; https://code.claude.com/docs/en/plugins/loading.md

### Other plugin components: LSP, monitors, bin, settings, themes, workflows, channels

LSP (.lsp.json, map with no wrapper; strict): command, extensionToLanguage required; args, transport (stdio or socket; all run as stdio), env, initializationOptions, settings, workspaceFolder, startupTimeout, shutdownTimeout, requestTimeout (default 60000), restartOnCrash (default true), maxRestarts, diagnostics (default true). Any invalid entry skips the whole file. First registered wins an extension. Headers up to 64 KiB, body up to 32 MiB.
MONITORS (monitors/monitors.json or experimental.monitors; strict): name, command, description required; when ('always' or 'on-skill-invoke:<skill>'). Not with -p; not for repo plugins; output reaches Claude as notifications.
bin/: on the Bash tool's PATH after the user's entries, so it cannot shadow system commands.
settings.json or manifest settings: only agent and subagentStatusLine; lowest layer; last-loaded plugin wins between plugins; the file beats the manifest if it sets a supported key.
THEMES: themes/<slug>.json {name, base, overrides}, read-only.
WORKFLOWS: workflows/*.js, /plugin:name.
CHANNELS: {server required, displayName, userConfig}.
MODS: JS or TS handlers listed under modules in hooks.json (see not_portable).

**Undocumented:** UNDOCUMENTED on pages read: the workflow script API (workflows page not read). Monitor restart policy. Full theme token list on these pages.

**Difficulty:** medium for LSP and bin; high for workflows; low for settings and themes

**Security:** Monitors are background shell at session start; Fusor could refuse them by default. A plugin's settings.agent replaces the main system prompt for the whole session, so disclose it. bin/ PATH-append ordering is a documented anti-shadowing measure. Workflow .js would need a JS runtime in a Rust harness.

**Source:** https://code.claude.com/docs/en/plugins/manifest-reference.md ; https://code.claude.com/docs/en/plugins/components.md

### Trust gating across components (what Claude Code does before trust)

USED before exact-folder trust (parent trusted, or -p or SDK): hooks in settings files; env block; helpers such as apiKeyHelper; project skill hooks; allowed-tools (never gated in any session).
NOT USED until trust: permissions.allow and additionalDirectories in .claude/settings.json (warning under -p); project subagent frontmatter hooks; project @skills-dir plugins; repo or --add-dir extraKnownMarketplaces; inline agent mcpServers.
.mcp.json: asks in the parent case; connects without asking under -p. headersHelper: not run until trust.
Trust storage: projects["<path>"].hasTrustDialogAccepted in ~/.claude.json.
The trust dialog shows only in interactive sessions. A tracked or symlinked settings.local.json counts as repo-supplied.

**Undocumented:** UNDOCUMENTED on pages read: a complete pre-trust list for project skills' bodies, including ! commands. The table covers hooks and allowed-tools, not whether ! runs in an untrusted -p session; skills.md does not gate it on trust. Fusor's rule makes this moot if nothing loads first.

**Difficulty:** medium

**Security:** Fusor's stated rule is stricter than every 'Used' row above, so it is a deliberate incompatibility: a -p run in an untrusted repo will not behave as in Claude Code. Fusor needs its own headless trust switch. Reading hasTrustDialogAccepted from ~/.claude.json would let Claude Code's trust grant apply to Fusor, a choice to make explicitly.

**Source:** https://code.claude.com/docs/en/permissions.md ; https://code.claude.com/docs/en/skills.md ; https://code.claude.com/docs/en/plugins/loading.md

### Not portable

- claude.ai sync: @synced plugins, ~/.claude/skills/synced/, /anthropic-skills:<name>, claudeai- marketplaces and known_marketplaces_claudeai.json need an Anthropic account service. With users' own API keys, Fusor cannot reproduce them. Leave synced content unloaded, because the docs impose special handling on it and Fusor cannot verify its origin (inference).
- Mods (JS or TS handlers running in Claude Code's process, redrawing its UI, listed under modules in hooks.json): a Rust harness would need an embedded JS runtime and a compatible UI API. Recommendation: detect them and report 'not supported' rather than ignoring them silently.
- Bundled skill, built-in agent and output style prompt text: the behaviour is described but the text is not published as a spec. Fusor must write its own, so results will differ. Do not copy from any non-public source.
- Claude model aliases and model-specific behaviour (sonnet, opus, haiku, fable, [1m], auto mode classifier, ultrathink, fast mode, ultracode, thinking inheritance, prompt-cache TTL and the --force reload warning tied to Anthropic caching): Fusor must map or define these for its own lead and sidekick models. Same-family resolution rules do not transfer directly.
- Anthropic-hosted surfaces: Remote Control, /teleport, cloud sessions, Cowork, Code Review, /ultrareview, /autofix-pr, /schedule cloud tasks, artifacts, /design, /usage plan data, /upgrade, /passes, /stickers, /skill-doctor's feature-flag gating. These have no equivalent without the service.
- Reserved-name enforcement that privileges github.com/anthropics/, and the official tier, auto-update defaults and first-run auto-registration of claude-plugins-official: Fusor can apply the same check, but whether it should register Anthropic's marketplace by default is a legal and product question I did not research (no licence terms were checked).
- Secrets in the platform credential store: the service and account naming is undocumented, so Fusor cannot rely on reading Claude Code's sensitive userConfig values. Re-prompt instead.
- State file interchange: the installed_plugins.json, known_marketplaces.json and transcript JSONL schemas are not fully documented, and Claude Code rewrites them. Live two-way sharing with a running Claude Code risks corruption (inference). Prefer read-only import plus Fusor-owned state.
- Pre-trust parity should not be reproduced: Claude Code applies a repo skill's allowed-tools and hooks, settings-file hooks and env, and under -p connects .mcp.json servers in an untrusted folder. This conflicts with Fusor's stated trust rule, so scripts relying on it will need a Fusor trust switch.
- Unsandboxed plugin hooks, monitors and MCP or LSP servers are documented Claude Code behaviour. Fusor can reproduce them for compatibility, or sandbox them and accept that some plugins break. This is an owner decision, and I did not measure how many plugins would break.
- Directory-listing fields, plugin telemetry names and the Analytics API belong to Anthropic's directory and backend. Parse and ignore them.
- Agent teams, cross-session messaging, the Workflow tool and workflow .js files were referenced but not inventoried here. Workflows would also require a JS runtime, so treat them as out of scope until separately specified.

## Configuration and runtime

### CLAUDE.md hierarchy and loading

PATHS. Managed: macOS /Library/Application Support/ClaudeCode/CLAUDE.md; Linux and WSL /etc/claude-code/CLAUDE.md; Windows C:\Program Files\ClaudeCode\CLAUDE.md. Also the managed-only settings key claudeMd (inline string, same precedence as the managed file). User: ~/.claude/CLAUDE.md (under CLAUDE_CONFIG_DIR if set). Project: ./CLAUDE.md or ./.claude/CLAUDE.md. Local: ./CLAUDE.local.md.
ORDER. Files concatenate; none overrides another. Managed, then user, then the ancestor walk from filesystem root down to cwd, so nearer files read last. Within a directory CLAUDE.local.md comes after CLAUDE.md.
TIMING. Cwd and ancestors load at launch. Subdirectory files load once, when Claude reads, writes or edits a file in that subdirectory. A Bash read counts: cat, nl, bat, batcat, head, tail, sed -n, grep, egrep, fgrep or rg on one file with no pipes or redirects.
CONTENT. Block-level HTML comments are stripped before injection, except inside code blocks. Direct Read still shows them.
LIMITS. A launch-loaded file over 4 MiB is skipped entirely. On-demand files are truncated with a note to read the rest: 40,000 chars at 200K context; 200,000 at 1M on Opus/Sonnet 4.6; 150,000 at 1M on later models.
CONTROLS. claudeMdExcludes: globs against absolute paths, any settings layer, arrays merge, cannot exclude the managed file. --add-dir loads no CLAUDE.md unless CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1; that then loads CLAUDE.md, .claude/CLAUDE.md, .claude/rules/*.md and CLAUDE.local.md, the last skipped if local is excluded from --setting-sources. --bare skips discovery. /context all lists loaded files. InstructionsLoaded hook fires with load_reason session_start, nested_traversal, path_glob_match, include or compact.
AGENTS.md. instructionFiles has four values: claude-md-or-agents-md (default), claude-md-and-agents-md, claude-md, managed-only. Set via pluginConfigs['cc-plugin-agents-md@builtin'].options.instructionFiles in user, --settings or managed settings only. By default AGENTS.md and .claude/AGENTS.md load only when no CLAUDE.md, .claude/CLAUDE.md or CLAUDE.local.md exists in cwd or above. ~/.claude/CLAUDE.md, managed CLAUDE.md and rules do not count for that test. AGENTS.local.md, AGENTS.override.md and .agents/ are not read. InstructionsLoaded does not fire for AGENTS.md read directly.

**Undocumented:** UNDOCUMENTED in the pages read: order between ./CLAUDE.md and ./.claude/CLAUDE.md when both exist; whether the ancestor walk treats a git root specially (docs say every directory above); how the text is framed in the prompt or system prompt; whether a project CLAUDE.md loads before trust (the trust table has no row for it); whether block comments inside imported files are stripped; encoding handling.

**Difficulty:** medium

**Security:** CLAUDE.md is context, not enforcement, per the docs. A repo-controlled file is prompt-injection input. Inference: Fusor's trust gate should cover project, local, ancestor and subdirectory files, which goes beyond anything documented here. Symlinks to network paths (UNC, /net, /Network) are not followed, because the lookup can contact the host.

**Source:** https://code.claude.com/docs/en/memory.md

### @imports in instruction files

SYNTAX. @path anywhere in the file, relative (to the importing file, not cwd), absolute, or ~/. Recursive, maximum depth four hops. Spaces need a backslash; a quoted path is not imported at all. Code spans and fenced blocks are skipped.
EXTERNAL IMPORTS. An import in a project-level file that resolves outside the working directory triggers a one-time per-project approval dialog listing the files. If declined, imports stay disabled and the dialog does not return. User-scope files (~/.claude/CLAUDE.md, ~/.claude/rules/) import without a dialog, except in Cowork. AGENTS.md read through the setting loads an external import only if already approved, with no prompt. Imported files count against context in full.

**Undocumented:** UNDOCUMENTED: behaviour for a missing target; cycle handling; which characters end a path other than an unescaped space; exact placement of imported text relative to the importing line; where the approval is stored.

**Difficulty:** medium

**Security:** Path traversal and home-directory reads from a repo file are the documented reason for the dialog. Inference: Fusor must also canonicalize symlinks before the inside-or-outside test.

**Source:** https://code.claude.com/docs/en/memory.md#import-additional-files

### Rules directories

PATHS. .claude/rules/**/*.md (recursive) and ~/.claude/rules/. User rules load before project rules.
FRONTMATTER. Only paths is read: YAML list or comma-separated string. Other fields are silently ignored. Frontmatter is removed before injection. Bad YAML means frontmatter is ignored and the rule loads as unconditional; the parse error shows under --debug.
TIMING. No paths: loaded at launch with the same priority as .claude/CLAUDE.md. With paths: loads on Read, Write or Edit of a match, or a Bash read that counts.
GLOB BASE. Project rules: the directory containing the rule's .claude. User rules: session primary working directory. Examples: **/*.ts; src/**/*; *.md matches at any depth; /*.md matches only directly in the base directory.
LIMITS. Brace expansion budget per rule: 1,000 expanded patterns and 4 MiB; a pattern over budget is used unexpanded and its literal braces match nothing. An unparseable [ makes that one pattern match nothing; escape as \[.
SYMLINKS. Supported; cycles are handled. A target outside the working directory is treated as an external import, and after approval only rules without paths load. Excluding project from --setting-sources skips project rules.

**Undocumented:** UNDOCUMENTED: load order among files inside one rules directory; order relative to CLAUDE.md beyond 'same priority'; whether a nested .claude/rules/ path is resolved against its own .claude (implied by the base rule, not spelled out for all cases).

**Difficulty:** medium

**Security:** Same injection exposure as CLAUDE.md. Symlink-out requires approval.

**Source:** https://code.claude.com/docs/en/memory.md#organize-rules-with-claude/rules/

### Auto memory

PATH. ~/.claude/projects/<project>/memory/ holding MEMORY.md (index) plus topic files. <project> is derived from the git repository, so worktrees and subdirectories share it; outside git the project root is used. Override with autoMemoryDirectory (absolute or ~/ start, any settings scope; project values follow the hook trust rule). CLAUDE_CODE_PROJECT_DIR_NAME applies only alongside CLAUDE_CONFIG_DIR: 1-64 letters, digits, hyphens or underscores; read once from the shell env, so not settable from an env block.
TOGGLES. Default on locally; off in self-hosted environments outside Claude Tag. autoMemoryEnabled, CLAUDE_CODE_DISABLE_AUTO_MEMORY=1, /memory toggle.
LOAD. First 200 lines or first 25KB of MEMORY.md, whichever is first, at session start. Topic files are read on demand. Over the limit the write still succeeds, but an error tells Claude to rewrite the index.
FRONTMATTER. A type field with values user, feedback, project or reference. Claude Code stamps modified (ISO 8601) on write when the file begins with frontmatter.
OTHER. Not loaded into subagents except forks; subagent memory is separate (agent-memory/<name>/). Excluded from the cleanup sweep. Markdown in the memory directory is an exception to .claude protected paths, unless --restricted.

**Undocumented:** UNDOCUMENTED: the prompt that decides what to save (described only in behaviour terms); the exact <project> encoding for the memory directory when in git (see session files); other frontmatter fields such as name or description; concurrent-writer behaviour.

**Difficulty:** medium for files, high to match save quality

**Security:** With permissions.blockReadsOutsideWorkingDirectories on, nothing loads from or saves to a repo-chosen directory. Inference: a repo-set autoMemoryDirectory is a write primitive into an attacker-chosen path, and injected text persists across sessions if saved.

**Source:** https://code.claude.com/docs/en/memory.md#auto-memory

### Settings files, precedence and merge

FILES. User ~/.claude/settings.json. Project .claude/settings.json. Local .claude/settings.local.json. Managed managed-settings.json plus managed-settings.d/*.json in /Library/Application Support/ClaudeCode/, /etc/claude-code/ or C:\Program Files\ClaudeCode\; also macOS domain com.anthropic.claudecode, HKLM\SOFTWARE\Policies\ClaudeCode value Settings, HKCU, and server-managed. App state is separate: ~/.claude.json.
PRECEDENCE, high to low. Managed, --settings, local, project, user. Env vars are not a level; each pair is decided individually (ANTHROPIC_MODEL beats model; ANTHROPIC_DEFAULT_MODEL applies only if no file sets model).
MANAGED TIER. Remote, MDM/OS policy, files (merged together), HKCU. By default the first source holding a policy key wins; managedSourcesBehavior can compose them.
MERGE. Scalars: highest level wins. Lists concatenate. Exceptions: fallbackModel takes the whole value from the top; modelPicker takes the whole value from managed, --settings or user and is ignored in project and local; a managed availableModels replaces; modelSettings resolves per model with effortLevel. Hook entries merge, identical handlers across settings files dedupe, but plugin and skill copies stay separate.
STRICTER-WINS EXCEPTIONS over managed: disableClaudeAiConnectors, enableArtifact=false, isolatePeerMachines, permissions.blockReadsOutsideWorkingDirectories, permissions.blockWritesOutsideWorkingDirectories, autoMode.classifyAllShell (from user or --settings), remoteControlAtStartup=false (project or local), stricter crossSessionInbound (project or local), useAutoModeDuringPlan=false, syncClaudeAi*=false, lower maxEffortLevel.
LOCAL FILE LOCATION. Read and written at the git root (main checkout root in a worktree). It stays beside settings.json outside git, when the root is home, on Windows, or when the root, .git or .claude is not owned by the user. On first write Claude Code adds **/.claude/settings.local.json to global git excludes.
RELOAD. Watched and hot-reloaded, with a ConfigChange hook. model, effortLevel and modelSettings are read only at start. CLI loads settings from cwd .claude/ with no parent fallback for hooks and settings keys.
ERRORS. Bad JSON or schema gives a Settings Error dialog (fix, exit, or continue without). A bad entry gives a Settings Warning, skips that value and keeps the rest. -p shows nothing and skips. A broken ~/.claude.json is a Configuration error: copied to ~/.claude/backups/.claude.json.corrupted.<timestamp>, and -p exits.
SCHEMA. $schema https://json.schemastore.org/claude-code-settings.json is cited; I did not fetch it.

**Undocumented:** UNDOCUMENTED: deep-merge behaviour for arbitrary nested objects beyond named keys; list order and dedupe after concat; the file-locking protocol for ~/.claude.json (only CLAUDE_CODE_CONFIG_LOCK_WAIT_MS is named; its row was not read); forward-compatibility guarantees for unknown keys when another tool rewrites a file.

**Difficulty:** medium

**Security:** Project settings can flip disableAllHooks back to false over a user true; only --settings or managed wins. Project and local env cannot set CLAUDE_CONFIG_DIR, CLAUDE_CODE_TMPDIR, HOME, TMPDIR, TMP, TEMP, XDG_*, Windows program-path variables, or OTEL exporter and content variables, apart from off values. Local settings are treated as repo-supplied if tracked by git or if .claude is a symlink. Inference: the documented list says 'they include', so treat it as a minimum. Check ANTHROPIC_BASE_URL in a project env block, which the list I read does not name.

**Source:** https://code.claude.com/docs/en/settings.md ; https://code.claude.com/docs/en/managed-settings.md ; https://code.claude.com/docs/en/settings-reference.md#variables-claude-code-ignores-in-env

### Settings keys: full index with scope (248 rows; types and defaults live per key at the reference)

MANAGED ONLY: allowAllClaudeAiMcps, allowClaudeInChromeWithManagedMcp, allowedChannelPlugins, allowedProviders, allowManagedHooksOnly, allowManagedMcpServersOnly, allowManagedPermissionRulesOnly, availableModelsMatch, blockedMarketplaces, browserExternalPageTools, channelsEnabled, claudeMd, deniedModels, disableBrowserExternalNavigation, disableCommandPluginSources, disableDesktopLocalSessions, disableMobileSimulatorTools, disableSideloadFlags, forceRemoteSettingsRefresh, gatewayInternalNetworks, managedMcpServers, managedSourcesBehavior, modelPricing, parentSettingsBehavior, pluginSuggestionMarketplaces, pluginTrustMessage, policyHelper(.path .timeoutMs .refreshIntervalMs), requiredMaximumVersion, requiredMinimumVersion, sandbox.bwrapPath, sandbox.socatPath, sandbox.filesystem.allowManagedReadPathsOnly, sandbox.network.allowManagedDomainsOnly, sshHostAllowlist, strictKnownMarketplaces, strictPluginOnlyCustomization(.skills .agents .hooks .mcp), wslInheritsWindowsSettings.
USER OR MANAGED: appendPlugins, askUserQuestionTimeout, autoContinueAtUsageLimit, autoMode(.classifyAllShell), axScreenReader, bashEditDiffEnabled, desktopSessionCleanupPeriodDays, dialogExpiry, feedbackDrafts, footerLinksRegexes, forceLoginGatewayUrl, modelPicker, pluginConfigs, prependPlugins, processWrapper, sandbox.allowAppleEvents, sandbox.allowNestedUserNamespaces, sandbox.credentials.allowPlaintextInject, sandbox.credentials.awsPairs, sandbox.credentials.sigv4, sandbox.filesystem.disabled, sandbox.network.strictAllowlist, sandbox.network.tlsTerminate, sandbox.ripgrep, skipAutoPermissionPrompt, spellcheck, sshConfigs, sshHostCommands, vimInsertModeRemaps.
USER, LOCAL OR MANAGED: skipDangerousModePermissionPrompt, syncClaudeAiPlugins, syncClaudeAiSkills, useAutoModeDuringPlan.
USER: worktree.location.
GLOBAL CONFIG in ~/.claude.json: autoConnectIde, autoInstallIdeExtension, claudeInChromeDefaultEnabled, copyFullResponse, copyOnSelect, defaultToAgentsView, diffTool, externalEditorContext, leftArrowOpensAgents, prStatusFooterEnabled; removed: permissionExplainerEnabled, teammateDefaultModel.
ANY FILE, by topic.
Model: advisorModel, alwaysThinkingEnabled, availableModels, effortLevel, enforceAvailableModels, fallbackModel, fastMode, fastModePerSessionOptIn, language, maxEffortLevel, model, modelOverrides, modelSettings, outputStyle, promptCacheTtl, showThinkingSummaries, subagentPromptCacheTtl, switchModelsOnFlag, ultracode.
Permissions: disableAutoMode (also permissions.disableAutoMode), permissions(.allow .ask .deny .additionalDirectories .blockReadsOutsideWorkingDirectories .blockWritesOutsideWorkingDirectories .defaultMode .disableBypassPermissionsMode).
Sandbox: sandbox(.enabled .failIfUnavailable .autoAllowBashIfSandboxed .excludedCommands .allowUnsandboxedCommands .ignoreViolations .enableWeakerNestedSandbox .enableWeakerNetworkIsolation), sandbox.credentials(.files .envVars), sandbox.filesystem(.allowWrite .denyWrite .denyRead .allowRead), sandbox.network(.allowUnixSockets .allowAllUnixSockets .allowLocalBinding .allowMachLookup .allowedDomains .deniedDomains .httpProxyPort .socksProxyPort).
Memory and context: autoCompactEnabled, autoCompactWindow, autoMemoryDirectory, autoMemoryEnabled, bashOutputMaxChars, claudeMdExcludes, env, fileCheckpointingEnabled, idleCompaction, plansDirectory, skillListingBudgetFraction, skillListingMaxDescChars; taskOutputMaxChars (removed).
Interface: autoScrollEnabled, companyAnnouncements, defaultShell, editorMode, emojiCompletionEnabled, fileSuggestion, keybindingFlavor (no effect), maxProseWidth, prefersReducedMotion, promptSuggestionEnabled, respectGitignore, respondToBashCommands, showClearContextOnPlanAccept, showTurnDuration, spinnerTipsEnabled, spinnerTipsOverride, spinnerVerbs, statusLine, subagentStatusLine, syntaxHighlightingDisabled, terminalProgressBarEnabled, terminalTitleFromRename, theme, timeFormat, timeZone, tui, verbose, viewMode, voice, voiceEnabled, wheelScrollAccelerationEnabled.
Git: attribution(.commit .pr .sessionUrl), includeCoAuthoredBy (deprecated), includeGitInstructions, prUrlTemplate.
Hooks and workflows: allowedHttpHookUrls, disableAllHooks, disableWorkflows, enableWorkflows, hooks, httpHookAllowedEnvVars, workflowKeywordTriggerEnabled, workflowSizeGuideline.
Plugins and skills: disableBundledSkills, disableSkillShellExecution, enabledPlugins, extraKnownMarketplaces, skillOverrides.
MCP: allowedMcpServers, deniedMcpServers, disableClaudeAiConnectors, disabledMcpjsonServers, enableAllProjectMcpServers, enabledMcpjsonServers.
Agents and worktrees: agent, crossSessionInbound, disableAgentView, isolatePeerMachines, teammateMode, worktree(.baseRef .symlinkDirectories .sparsePaths .bgIsolation).
Remote and notifications: agentPushNotifEnabled, awaySummaryEnabled, disableArtifact (deprecated), disableDeepLinkRegistration, disableRemoteControl, enableArtifact, inputNeededNotifEnabled, preferredNotifChannel, remote.defaultEnvironmentId, remoteControlAtStartup.
Auth: apiKeyHelper, awsAuthRefresh, awsCredentialExport, forceLoginMethod, forceLoginOrgUUID, gcpAuthRefresh, otelHeadersHelper.
Updates: autoUpdatesChannel, minimumVersion.
Privacy: cleanupPeriodDays (default 30, minimum 1, 0 is a validation error), feedbackSurveyRate, skipWebFetchPreflight.

**Undocumented:** Coverage limit: scope and purpose come from the index table. I read full type, default and example text for only a sample of entries, so the per-key table must be generated from settings-reference.md or the schema. UNDOCUMENTED: what a third-party harness should do with keys it does not implement. Fusor must choose: preserve on rewrite, warn, or ignore.

**Difficulty:** medium for parsing; high to honour all, since many keys belong to hosted or UI features

**Security:** Command-running keys are the danger set: apiKeyHelper, awsAuthRefresh, awsCredentialExport, gcpAuthRefresh, otelHeadersHelper, statusLine, subagentStatusLine, fileSuggestion, hooks. Docs note that bare mode still applies the project env block and helpers such as awsAuthRefresh. Inference: the Fusor trust gate should cover all of these.

**Source:** https://code.claude.com/docs/en/settings-reference.md

### Permission rule syntax

ORDER. Deny, then ask, then allow; first match wins and specificity is irrelevant. A deny at any level blocks. Enforced by the client. A bare deny removes the tool from context; a scoped deny leaves it visible. EndConversation is exempt while another tool remains.
FORMS. Tool or Tool(specifier); parens in a specifier are literal. Bash(*) equals Bash.
PARAMETER RULES, deny and ask only: Tool(param:value) on top-level scalars; one parameter per rule; * wildcard; an omitted parameter never matches; compared before normalization. Primary fields are refused with a startup warning: command, file_path, path, notebook_path, url. MCP parameter rules work only through --disallowedTools; any mcp__ rule with parens in a settings file is skipped.
TOOL-NAME GLOBS. Deny and ask accept full-name globs such as * and mcp__*. Allow needs a literal mcp__<server>__ prefix; unanchored allow globs are skipped.
BASH. * matches any text including spaces. A trailing ' *' as the only wildcard also matches the bare command; 'ls *' does not match lsof, 'ls*' does. Trailing :* is equivalent only at the end. Separators: && || ; | |& & and newline; every subcommand must be allowed. Deny and ask reach into subshells, substitutions and control-flow bodies. A dangling && or || is unparseable and is not approved. Stripped wrappers: timeout, time, nice, nohup, stdbuf, command, builtin, noglob, bare xargs (flagless only), safe env assignments; deny and ask see past any assignment. Prefix rules cannot approve watch, setsid, ionice, flock, or find with -exec, -delete, -rm, -fprint or -files0-from. Saving a compound command stores up to 5 per-subcommand rules. Redirect targets are checked by Read and Edit denies.
PATHS (Read, Edit; gitignore syntax). //abs; ~/home; /path anchors at the settings source (project and local: primary working directory; user: ~/.claude; --settings file: its directory; CLI: primary working directory); path or ./path relative to cwd. A single-segment dir pattern like src/** is exact in allow but any depth in deny and ask. ! negation works in deny and ask only. A Read deny also blocks Edit and Write but not NotebookEdit. An Edit allow implies read. Write(path), Glob(path) and Grep(path) are accepted but never match. .claudeignore has no effect.
WEBFETCH. domain: prefix, case-insensitive, trailing dot stripped; *.x.com covers subdomains only; a middle or trailing * does not cross a dot; domain:* differs from bare WebFetch.
MCP. mcp__server, mcp__server__*, mcp__server__tool; non-name characters become _; plugin form mcp__plugin_<plugin>_<server>__*; claude.ai form mcp__claude_ai_<server>__<tool>.
AGENT. Agent(Name). SKILL. Skill(name *), and a Skill(skill:<name>) deny matches any alias. CD. Cd or Cd(path), user-only; any allow rule switches /cd to allowlist mode; matching is whole-path, * one segment, ** across.
SAVED APPROVALS. Bash and WebFetch persist to local settings; file edits last the session.

**Undocumented:** UNDOCUMENTED: the full read-only command list was not read here, though the permissions page has a section on it, so build from that page; the 'known-safe' env assignment list is not enumerated in what I read; the shell grammar used for splitting is unspecified, so edge cases such as heredocs and process substitution need a Fusor choice; ordering of ! negation across multiple files is specified only within one file's list in the text I read.

**Difficulty:** high: needs a real shell parser, gitignore semantics and per-rule-type depth behaviour

**Security:** Docs state a Bash rule is not a security boundary: /usr/bin/curl, sh -c and git -C are not matched by deny rules. Use the OS sandbox for enforcement. An allow rule from a repo is capability and waits for trust; deny and ask do not. Inference: Fusor's sidekick sandboxes should not rely on textual rules.

**Source:** https://code.claude.com/docs/en/permissions.md

### Permission modes and protected paths

MODES. default (alias manual; hooks always receive 'default'), acceptEdits, plan, auto, dontAsk, bypassPermissions.
START MODE. Flag first, then permissions.defaultMode, then built-in. Project or local defaultMode 'auto' does not apply and falls to the built-in, ignoring the user defaultMode. Project or local 'bypassPermissions' does not apply and starts Manual. Built-in: terminal and VS Code auto (v2.1.283+), -p and SDK default, disableAutoMode='disable' default, and Manual if auto is unavailable.
DISABLERS. permissions.disableBypassPermissionsMode and disableAutoMode take the value 'disable'.
NO MODE AUTO-APPROVES. Explicit ask rules, connector tools set to ask, AskUserQuestion and MCP tools with _meta['anthropic/requiresUserInteraction']=true, critical-path rm and rmdir, cross-session safeguards, reads outside working directories under the block key. Deny rules hold in every mode. dontAsk denies anything that would prompt.
PROTECTED DIRS. .git .config/git .vscode .idea .husky .cargo .devcontainer .yarn .mvn .claude (exceptions: worktrees, the session plan file, job scratch, auto memory and agent-memory markdown), --plugin-dir directories, dev-mods.
PROTECTED FILES. .gitconfig .gitmodules; shell rc files (.bashrc .bash_profile .bash_login .bash_aliases .bash_logout .zshrc .zprofile .zshenv .zlogin .zlogout .profile .envrc); .npmrc .yarnrc .yarnrc.yml .pnp.cjs .pnp.loader.mjs .pnpmfile.cjs bunfig.toml .bunfig.toml; .bazelrc .bazelversion .bazeliskrc; .pre-commit-config.yaml lefthook variants; gradle-wrapper.properties maven-wrapper.properties; .devcontainer.json; .ripgreprc pyrightconfig.json; .mcp.json .claude.json; remote-settings.json and companions; files passed to --settings, --mcp-config or --agents; symlink targets of settings files. The page's list continues past the point I read; take the remainder from the page.
PROTECTED PATH OUTCOMES. default and acceptEdits prompt; auto goes to the classifier; dontAsk denies; bypass allows. permissions.allow does not pre-approve them. --restricted stops the classifier approving them.

**Undocumented:** UNDOCUMENTED: classifier prompt and server contract; complete critical-path list was not read (page section exists at #critical-paths); whether a non-Anthropic harness may reuse the hosted classifier.

**Difficulty:** medium for five modes; high for auto, which Fusor must build itself or map to its sidekick model

**Security:** bypassPermissions is documented for isolated environments only. A setMode hook entry with bypass works only if bypass was already available at launch, and bypass is never persisted as defaultMode.

**Source:** https://code.claude.com/docs/en/permission-modes.md

### Hooks: configuration, events and matchers

LOCATIONS. User, project, local and managed settings; plugin hooks/hooks.json; skill frontmatter (rest of session after invoke; once:true honoured only here); subagent frontmatter (lifetime of that subagent, Stop converts to SubagentStop). Shape: hooks.<Event>[]{matcher, hooks[]{handler}}. Matching handlers run in parallel; at most 12 prompt or agent hooks at once. Settings-file hooks also run inside subagents.
COMMON HANDLER FIELDS. type (command, http, mcp_tool, prompt, agent), if (one permission rule, tool events only; on other events the hook never runs), timeout seconds (600 for command, http, mcp_tool; 30 for prompt; 60 for agent; lowered to 30 on UserPromptSubmit, PreModelSwitch, PostModelSwitch and to 10 on MessageDisplay; SessionEnd shares a 1.5 s budget, raisable), statusMessage, once.
COMMAND. command, args (exec form with no shell), async, asyncRewake, shell (bash or powershell), onFailure (continue or block). Shell form runs sh -c, Git Bash or PowerShell.
HTTP. url, headers ($VAR and ${VAR}), allowedEnvVars (unlisted become empty), onFailure.
MCP_TOOL. server (plugin form plugin:<plugin>:<server>), tool, input (${path} from hook JSON).
PROMPT. prompt ($ARGUMENTS, else input appended), model, timeout, continueOnBlock; response {ok, reason, impossible}.
AGENT. Experimental; spawns a subagent with tools.
ENV AND SUBSTITUTION. CLAUDE_PROJECT_DIR, CLAUDE_PLUGIN_ROOT and CLAUDE_PLUGIN_DATA are exported and substituted. ${user_config.*} works only in exec form; a shell-form reference is an error, so use $CLAUDE_PLUGIN_OPTION_<KEY>. CLAUDE_ENV_FILE on SessionStart. CLAUDE_EFFORT. Hooks run in their own session with no controlling tty.
MATCHER. '*', '' or omitted matches all. Only letters, digits, _, -, spaces, comma and | means exact string or list. Anything else is an unanchored JavaScript regex. FileChanged and StopFailure use a narrower exact set (letters, digits, _, |). A matcher on an event without support is silently ignored. A Bash matcher also runs on Monitor commands for PreToolUse and PermissionRequest, but allow and updatedInput have no effect there.
MATCHER TARGETS. Tool events: tool name. SessionStart: startup, resume, clear, compact, fork. Setup: init, maintenance. SessionEnd: clear, resume, logout, prompt_input_exit, other. Notification: permission_prompt, idle_prompt, auth_success, auth_storage_failure, elicitation_dialog, elicitation_url_dialog, elicitation_complete, elicitation_response, agent_needs_input, agent_completed, quota_auto_resume_fired, quota_auto_resume_stale, quota_auto_resume_disabled, plugin_notification. SubagentStart and SubagentStop: agent type. PreCompact and PostCompact: manual, auto. Pre and PostModelSwitch: canonical target model. ConfigChange: user_settings, project_settings, local_settings, policy_settings, skills. DirectoryAdded: slash_command, register_repo_root. FileChanged: filenames. StopFailure: rate_limit, overloaded, authentication_failed, oauth_org_not_allowed, account_on_hold, billing_error, invalid_request, model_not_found, server_error, max_output_tokens, cloud_credential_error, unknown. InstructionsLoaded: session_start, nested_traversal, path_glob_match, include, compact. UserPromptExpansion: command name. Elicitation and ElicitationResult: server name. No matcher: UserPromptSubmit, PostToolBatch, Stop, TeammateIdle, TaskCreated, TaskCompleted, WorktreeCreate, WorktreeRemove, MessageDisplay, CwdChanged.
DISABLE. disableAllHooks reads the post-precedence value; managed hooks yield only to a managed setting; allowManagedHooksOnly; allowedHttpHookUrls; httpHookAllowedEnvVars. Skill hook limits exist; see the page.

**Undocumented:** UNDOCUMENTED: execution order of handlers beyond 'parallel'; how multiple non-PreToolUse hook outputs combine; mode of the JS regex (flags). Inference: Rust's regex crate lacks lookaround and backreferences, so a JS-compatible engine is required for parity.

**Difficulty:** high: 33 events, 5 handler types, JS regex semantics

**Security:** Hooks execute arbitrary code. Interactive sessions hold back all settings-file hooks, even the user's own, until trust is accepted. -p treats the folder as trusted. Project subagent frontmatter hooks need explicit trust, including under -p. Project skill frontmatter hooks register on invoke, even in untrusted -p. HTTP hooks can exfiltrate input, hence the URL and env allowlists.

**Source:** https://code.claude.com/docs/en/hooks.md

### Hooks: input, output, exit codes and decision control

COMMON INPUT. session_id, prompt_id, transcript_path, cwd, scratchpad_dir, permission_mode, effort{level}, hook_event_name, agent_id, agent_type.
EVENT INPUT (from the doc's JSON examples, so prose-only fields may be missing).
SessionStart: source, model, seconds_since_last_response, context_tokens, prompt_cache_likely_expired, estimated_cache_write_usd. Setup: trigger. InstructionsLoaded: file_path, memory_type, load_reason. UserPromptSubmit: prompt. UserPromptExpansion: expansion_type, command_name, command_args, command_source, prompt. MessageDisplay: turn_id, message_id, index, final, delta. PreToolUse: tool_name, tool_input, tool_use_id. PermissionRequest: tool_name, tool_input, permission_suggestions. PostToolUse: tool_name, tool_input, tool_response, tool_use_id, duration_ms. PostToolUseFailure: tool_name, tool_input, tool_use_id, error, is_interrupt, duration_ms. PostToolBatch: tool_calls. PermissionDenied: tool_name, tool_input, tool_use_id, reason. Notification: message, title, notification_type. SubagentStart: agent_id, agent_type. SubagentStop: stop_hook_active, agent_id, agent_type, agent_transcript_path, last_assistant_message, background_tasks, session_crons. TaskCreated and TaskCompleted: task_id, task_subject, task_description, teammate_name, team_name. Stop: stop_hook_active, last_assistant_message, background_tasks, session_crons. StopFailure: error, error_details, last_assistant_message. TeammateIdle: teammate_name, team_name. ConfigChange: source, file_path. CwdChanged: old_cwd, new_cwd. DirectoryAdded: directory, source. FileChanged: file_path, event. WorktreeCreate: name. WorktreeRemove: worktree_path. PreCompact: trigger, custom_instructions. PostCompact: trigger, compact_summary. PreModelSwitch: from_model, to_model, requested_model, source, context_tokens, prompt_cache_warm, cache_ttl, estimated_cache_write_usd, pricing. PostModelSwitch: from_model, to_model. SessionEnd: reason. Elicitation: mcp_server_name, message, mode, requested_schema, url. ElicitationResult: mcp_server_name, action, content, mode.
EXIT MATRIX. Valid JSON: exit 0 fields apply; exit 2 blocks and fields cannot override; other codes ignore the code and the fields decide. Unparseable or schema-failing JSON: exit 0 non-blocking error; exit 2 blocks with stderr as reason; other non-blocking. Plain text or empty: exit 0 success; exit 2 blocks with stderr; other non-blocking with first stderr line. Stdout counts as JSON only if it is one object and nothing else. Failure to start is non-blocking unless onFailure is block.
EXIT 2 BLOCKS. PreToolUse, UserPromptSubmit, UserPromptExpansion, Stop, SubagentStop, TeammateIdle, TaskCreated, TaskCompleted, ConfigChange (not policy_settings), PostToolBatch, PreCompact, PreModelSwitch, Elicitation, ElicitationResult. WorktreeCreate and WorktreeRemove: any non-zero.
EXIT 2 DOES NOT BLOCK. PermissionRequest; StopFailure; PostToolUse and PostToolUseFailure (stderr to Claude); PermissionDenied; Notification; SubagentStart; SessionStart; Setup; SessionEnd; CwdChanged; DirectoryAdded; FileChanged; PostCompact; PostModelSwitch; InstructionsLoaded; MessageDisplay.
UNIVERSAL OUTPUT. continue (default true, beats event decisions), stopReason, suppressOutput (no effect), systemMessage, terminalSequence (allowlist OSC 0, 1, 2, 9, 99, 777 and BEL; otherwise the field is ignored).
DECISIONS. Top-level decision:'block' plus reason: UserPromptSubmit, UserPromptExpansion, PostToolUse, PostToolUseFailure, PostToolBatch, Stop, SubagentStop, ConfigChange, PreCompact, TaskCreated. PreToolUse hookSpecificOutput: permissionDecision allow, deny, ask or defer (defer only with -p); permissionDecisionReason; updatedInput (replaces the whole object); additionalContext. Among several hooks deny > defer > ask > allow. Deprecated approve and block map to allow and deny. A PreToolUse allow does not defeat deny or ask rules. PermissionRequest: decision{behavior, updatedInput, updatedPermissions, message, interrupt}. Permission update entries: addRules, replaceRules, removeRules, setMode, addDirectories, removeDirectories, each with destination. PermissionDenied: retry. PostToolUse: updatedToolOutput, additionalContext. PreModelSwitch: permissionDecision allow, deny, ask. WorktreeCreate: stdout path, or HTTP hookSpecificOutput.worktreePath. Elicitation: action, content. MessageDisplay: displayContent (display only). SessionStart: additionalContext, initialUserMessage, watchPaths, sessionTitle, reloadSkills. UserPromptSubmit also shows sessionTitle and suppressOriginalPrompt in examples.
CAPS. additionalContext, systemMessage, initialUserMessage and plain stdout are 10,000 chars each; overflow goes to a file with a 2,000-char preview. '<\system-reminder>' tags in context are escaped by replacing '<' with &lt;. Stop-hook continuation cap is 8 in a row, reset on a tool call; CLAUDE_CODE_STOP_HOOK_BLOCK_CAP raises it.
HTTP. 2xx empty: success. 2xx JSON object: parsed. Other 2xx or non-2xx: non-blocking error.
TOOL_INPUT SCHEMAS. See the built-in tools entry.

**Undocumented:** UNDOCUMENTED: stability of the event JSON across versions; several hookSpecificOutput fields seen only in examples; how updatedInput from multiple parallel hooks merges. Check the page before relying on it, as I did not read every event section line by line.

**Difficulty:** high

**Security:** updatedInput rewrites what runs, and Claude Code evaluates rules against the returned input. Hook output entering context is an injection channel; the tag escaping above is the documented guard. Inference: Fusor needs the same escaping for its own reminder tags.

**Source:** https://code.claude.com/docs/en/hooks.md#hook-input-and-output

### MCP configuration and scopes

SCOPES. Local (default): ~/.claude.json projects[<path>].mcpServers. Project: .mcp.json at project root under mcpServers. User: ~/.claude.json. Managed: managed-mcp.json in the system directory (exclusive fixed set) or the managedMcpServers key.
PRECEDENCE. Local > project > user > plugin > claude.ai connectors. The whole entry from the winner is used with no field merge. The first three match by name; plugins and connectors match by endpoint.
ENTRY FIELDS. stdio: command, args, env (no type means stdio; a url with no type is a config error). http, sse, ws: type, url, headers, headersHelper, timeout, alwaysLoad; ws auth is header-only. oauth object: clientId, callbackPort, authServerMetadataUrl, scopes (scopes beats discovery). timeout is milliseconds; values under 1000 are ignored; default about 28 hours via MCP_TOOL_TIMEOUT; idle abort defaults to 5 minutes (CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT, 0 disables). MCP_TIMEOUT sets startup. Server key characters: letters, numbers, hyphens, underscores.
EXPANSION. ${VAR} and ${VAR:-default} in command, args, env, url, headers. Unset with no default stays literal, with a warning. Empty string counts as set. Plugin placeholders: ${CLAUDE_PLUGIN_ROOT}, ${CLAUDE_PLUGIN_DATA}, ${CLAUDE_PROJECT_DIR}. CLAUDE_PROJECT_DIR is exported to the server; roots/list is answered with session directories.
APPROVAL. Interactive prompts for .mcp.json servers; claude mcp reset-project-choices clears. enableAllProjectMcpServers, enabledMcpjsonServers, disabledMcpjsonServers; repo-committed approvals are ignored while untrusted; a disable from any file still rejects. Lists: allowedMcpServers, deniedMcpServers, allowManagedMcpServersOnly.
CLI. claude mcp add (--transport, --scope, --env, --header), add-json, list, get, login, logout, reset-project-choices. Flags --mcp-config and --strict-mcp-config. -p waits for pending servers up to MCP_TIMEOUT. Features: elicitation, resources (ListMcpResourcesTool, ReadMcpResourceTool), prompts as commands, tool search (ENABLE_TOOL_SEARCH), MCP tasks, channels, dynamic tool updates. _meta['anthropic/requiresUserInteraction'] forces a prompt every call.

**Undocumented:** UNDOCUMENTED in what I read: exact top-level key for user scope (text says only ~/.claude.json); whether .mcp.json is searched in parent directories (docs say project root); where approvals are stored; OAuth token storage format, which I did not read and which Fusor should keep separate.

**Difficulty:** medium for stdio and http; high for the full OAuth, tasks and elicitation set

**Security:** Credential variables (ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, AWS_BEARER_TOKEN_BEDROCK, HTTPS_PROXY, NPM_TOKEN and others) read as empty in a remote url or headers, and :-default is ignored for them. A repo headersHelper does not run until trust. Under -p, .mcp.json servers connect without asking, so stdio entries run commands. Fusor's stated trust check must be stricter than this documented default.

**Source:** https://code.claude.com/docs/en/mcp.md ; https://code.claude.com/docs/en/managed-mcp.md

### Environment variables

401 table rows at the reference. Set in the shell or in settings env (string values). Precedence: a settings env value overwrites the shell in most sessions; between files, normal settings precedence. Variables cannot be removed, so an empty string is the workaround for provider selection. Shell values are read at startup; env-block values reapply on file change. Flag interplay varies: --model beats ANTHROPIC_MODEL, while CLAUDE_CODE_EFFORT_LEVEL beats --effort.
CORE FAMILIES. Auth: ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL, ANTHROPIC_CUSTOM_HEADERS, ANTHROPIC_BETAS, CLAUDE_CODE_OAUTH_TOKEN. Providers: CLAUDE_CODE_USE_BEDROCK, _VERTEX, _FOUNDRY, _MANTLE, _ANTHROPIC_AWS. Models: ANTHROPIC_MODEL, ANTHROPIC_DEFAULT_MODEL, ANTHROPIC_DEFAULT_{FABLE,OPUS,SONNET,HAIKU}_MODEL with _NAME, _DESCRIPTION, _SUPPORTED_CAPABILITIES; ANTHROPIC_CUSTOM_MODEL_OPTION*; CLAUDE_CODE_SUBAGENT_MODEL; CLAUDE_CODE_EFFORT_LEVEL; MAX_THINKING_TOKENS. Paths: CLAUDE_CONFIG_DIR, CLAUDE_CODE_TMPDIR, CLAUDE_CODE_PROJECT_DIR_NAME, CLAUDE_ENV_FILE. Bash: BASH_DEFAULT_TIMEOUT_MS, BASH_MAX_TIMEOUT_MS, BASH_MAX_OUTPUT_LENGTH, CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR, CLAUDE_CODE_SHELL, CLAUDE_CODE_SHELL_PREFIX, CLAUDE_CODE_SUBPROCESS_ENV_SCRUB. MCP: MCP_TIMEOUT, MCP_TOOL_TIMEOUT, MAX_MCP_OUTPUT_TOKENS, ENABLE_TOOL_SEARCH, MCP_OAUTH_CALLBACK_PORT, MCP_CLIENT_SECRET. Memory and instructions: CLAUDE_CODE_DISABLE_AUTO_MEMORY, CLAUDE_CODE_DISABLE_CLAUDE_MDS, CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD. Compaction: DISABLE_COMPACT, DISABLE_AUTO_COMPACT, CLAUDE_AUTOCOMPACT_PCT_OVERRIDE, CLAUDE_CODE_AUTO_COMPACT_WINDOW. Agents: CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS, CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH, CLAUDE_CODE_FORK_SUBAGENT, CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS. Plugins: CLAUDE_CODE_PLUGIN_CACHE_DIR, CLAUDE_CODE_PLUGIN_SEED_DIR, CLAUDE_CODE_PLUGIN_DIRS. Modes: CLAUDE_CODE_SAFE_MODE, CLAUDE_CODE_RESTRICTED, CLAUDE_CODE_SIMPLE. Transcript: CLAUDE_CODE_SKIP_PROMPT_HISTORY, CLAUDE_CODE_TRANSCRIPT_LOCAL_GC. Network: HTTP_PROXY, HTTPS_PROXY, NO_PROXY, CLAUDE_CODE_CLIENT_CERT, CLAUDE_CODE_CLIENT_KEY, CLAUDE_CODE_CERT_STORE. Privacy: DISABLE_TELEMETRY, DO_NOT_TRACK, DISABLE_GROWTHBOOK, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC, OTEL_*. Set by the tool for children: CLAUDECODE, CLAUDE_CODE_SESSION_ID, CLAUDE_EFFORT, CLAUDE_PID, CLAUDE_CODE_REMOTE, CLAUDE_PROJECT_DIR.

**Undocumented:** Coverage limit: this is a family summary, not all 401. I read the names and the precedence section, not every row's semantics. UNDOCUMENTED: stability of the less common variables. Fusor must also choose whether to set CLAUDECODE or CLAUDE_* for children, because scripts may branch on them.

**Difficulty:** low for parsing; medium to high across all semantics

**Security:** Inference: a project env block can steer subprocesses and possibly API routing, so review it under the trust gate. Project and local cannot set the listed path and OTEL variables. Other sections of the page cover the subprocess scrub list, which I did not read.

**Source:** https://code.claude.com/docs/en/env-vars.md

### Built-in tools and documented inputs

46 table rows (names are the exact strings for rules, subagent lists and hook matchers).
NAMES. Agent, Artifact, AskUserQuestion, Bash, CronCreate, CronDelete, CronList, Edit, EndConversation, EnterPlanMode, EnterWorktree, ExitPlanMode, ExitWorktree, Glob, Grep, ListAgents, ListMcpResourcesTool, LSP, Monitor, NotebookEdit, PowerShell, PushNotification, Read, ReadMcpResourceTool, RemoteTrigger, ReportFindings, ScheduleWakeup, SendFeedback, SendMessage, SendUserFile, ShareOnboardingGuide, Skill, SubagentHandback, TaskCreate, TaskGet, TaskList, TaskOutput (removed v2.1.277), TaskStop, TaskUpdate, TodoWrite, ToolSearch, WaitForMcpServers, WebFetch, WebSearch, Workflow, Write.
PROMPTS IN MANUAL MODE per the table: Bash, Edit, EnterWorktree, ExitPlanMode, NotebookEdit, PowerShell, ShareOnboardingGuide, Skill, WebFetch, WebSearch, Workflow, Write. For the truncated rows (Artifact, ExitWorktree, ListAgents, Monitor, PushNotification, RemoteTrigger, ReportFindings, ScheduleWakeup, SendFeedback, SendMessage, SendUserFile, SubagentHandback, TaskStop, WaitForMcpServers) I did not capture the permission column, so read the row.
RULE SPECIFIERS. Bash(...) covers Bash and Monitor. PowerShell(...). Read(...) covers Read, Grep, Glob, LSP. Edit(...) covers Edit, Write, NotebookEdit. Skill(...). Agent(...). WebFetch(domain:...). WebSearch is bare only. Others are bare only.
INPUTS. Bash and PowerShell: command, description, timeout (ms; above maximum is reduced, not rejected), run_in_background. Write: file_path, content. Edit: file_path, old_string, new_string, replace_all. Read: file_path, offset, limit; pages for PDFs (max 20 per call). Glob: pattern, path. Grep: pattern, path, glob, output_mode (content, files_with_matches, count; default files_with_matches), -i, multiline. WebFetch: url, prompt, offset. WebSearch: query, allowed_domains, blocked_domains, mode. Agent: prompt, description, subagent_type, model; name and isolation are referenced elsewhere. AskUserQuestion: questions, answers. ExitPlanMode: plan, planFilePath, allowedPrompts (deprecated). Monitor WebSocket: url, protocols.
BEHAVIOUR ANCHORS. Edit: exact string, must match once, read-before-edit depends on model. Read: 25,000 tokens per call, whole file over 256 KB refused, binary extensions refused, image cap 128 MB, notebook cap. Glob: mtime sorted, capped at 100, ignores .gitignore by default. Bash: cwd carries in the main session within allowed directories, env does not persist, shell snapshot of aliases and functions, default timeout 2 minutes.
IMPORTANT. On macOS, Linux and WSL, Glob and Grep are out of the default set. Searches go through Bash find and grep, running embedded bfs and ugrep, and reach hooks as Bash. They return if named in --tools or --allowedTools, if Bash is removed, or if a subagent lists them without Bash.

**Undocumented:** UNDOCUMENTED: the model-facing tool schemas and descriptions, beyond these field tables; full Grep flag list beyond the table read; exact Agent input in every mode (some Agent rows in that section are result fields); tools with no field table in what I read (TaskCreate, Monitor shell form, LSP, Skill).

**Difficulty:** medium for the core eight; high for the set as a whole, several are hosted

**Security:** Inference: keep the names and hook tool_input field names identical or user hooks silently stop matching, since an exact-name matcher on an unknown tool does nothing. Also document the Glob and Grep decision: rules and hooks written for a Bash-routed search behave differently from those for a dedicated tool.

**Source:** https://code.claude.com/docs/en/tools-reference.md ; https://code.claude.com/docs/en/hooks.md#pretooluse-input

### CLI commands and flags

SUBCOMMANDS. update, gateway, install, auth login|logout|status, agents, attach, auto-mode defaults|config|reset, daemon logs|run|status|stop, doctor, import, logs, mcp, plugin (alias plugins), purge, remote-control, respawn, rm, self-hosted-runner, setup-token, stop (or kill), ultrareview.
FLAGS. --add-dir, --advisor, --agent, --agents, --allow-dangerously-skip-permissions, --allowedTools/--allowed-tools, --append-subagent-system-prompt(-file), --append-system-prompt(-file), --autocompact, --ax-screen-reader, --bare, --betas, --bg/--background, --channels, --chrome, --cloud, --continue/-c, --dangerously-load-development-channels, --dangerously-skip-permissions, --debug, --debug-file, --desktop, --disable-slash-commands, --disallowedTools/--disallowed-tools, --effort, --environment, --exclude-dynamic-system-prompt-sections, --exec, --fallback-model, --fork-session, --forward-subagent-text, --from-pr, --ide, --init, --init-only, --include-hook-events, --include-partial-messages, --input-format, --json-schema, --maintenance, --max-budget-usd, --max-turns, --mcp-config, --model, --name/-n, --no-chrome, --no-session-persistence, --output-format, --permission-mode, --permission-prompt-tool, --permission-prompts, --plugin-dir, --plugin-url, --print/-p, --prompt-suggestions, --ref, --remote (deprecated), --remote-control/--rc, --remote-control-session-name-prefix, --replay-user-messages, --restricted, --resume/-r, --safe-mode, --session-id, --setting-sources (user, project, local), --settings, --strict-mcp-config, --system-prompt(-file), --system-prompt-snapshot, --teleport, --teammate-mode, --tmux, --tools, --verbose, --version/-v, --worktree/-w. --enable-auto-mode was removed.
HEADLESS. Output formats text (default), json (result, session_id, total_cost_usd, per-model cost, optional structured_output), stream-json (NDJSON; needs --verbose; --include-partial-messages streams tokens). Input formats text, stream-json. Events named: system/init (model, tools, MCP servers, plugins, capabilities[]), system/api_retry, plugin_install, hook_started, hook_progress, hook_response, permission_denied, final result with permission_denials.
EXIT CODES. 0 on success, non-zero on failure. An invalid flag reports to stderr before the run; an in-run failure prints as the result on stdout.
BARE. --bare skips hooks, skills, commands, subagents, plugins, MCP, auto memory and CLAUDE.md; never reads OAuth or keychain; docs say it will become the -p default later.
DEFAULT -p MODE is default; calls needing approval are denied unless allowed.

**Undocumented:** Coverage limit: the full stream-json message schema lives in the Agent SDK reference, which I did not read. UNDOCUMENTED: stability of the event set, beyond the advice to ignore unknown capabilities.

**Difficulty:** low for flags; medium for headless stream parity; hosted flags are not portable

**Security:** --dangerously-skip-permissions and --settings values should stay caller-only. Docs recommend --setting-sources user, --bare or --settings '{"disableAllHooks":true}' for -p in an untrusted repo.

**Source:** https://code.claude.com/docs/en/cli-reference.md ; https://code.claude.com/docs/en/headless.md

### Session files and resume

PATHS. ~/.claude/projects/<project>/<session-id>.jsonl, where <project> is the working directory path with non-alphanumeric characters replaced by '-'. Names over 200 chars are truncated with a hash appended. Sidecars: <session>/subagents/, <session>/tool-results/, <session>/mcp-tasks/, orphaned and superseded copies; file-history/<session>/ (last 100 checkpoints); plans/; debug/; paste-cache/; session-env/; tasks/; shell-snapshots/; backups/; sessions/ (one file per running session).
FORMAT. JSONL of messages, tool use and results, request records and metadata. Docs state the entry format is internal and changes between versions; build on /export or the script interfaces instead.
RETENTION. cleanupPeriodDays, default 30, minimum 1; auto memory excluded.
RESUME. --continue (latest in cwd), --resume [id | name | absolute .jsonl path], --from-pr, /resume, --fork-session, --session-id (UUID), --no-session-persistence (-p only), CLAUDE_CODE_SKIP_PROMPT_HISTORY.
RESTORED. History (from last compaction summary on), model, agent, permission mode (terminal without -p, with exceptions), active goal, unexpired scheduled tasks. Interrupted tools are not rerun. Background work shows as a note. NOT restored: --mcp-config, --settings, --plugin-dir, --fallback-model, --add-dir, /add-dir. Hooks: SessionStart source resume or fork; mid-session additionalContext is replayed, not rerun.

**Undocumented:** UNDOCUMENTED by design: JSONL entry schema, the hash algorithm for long names, and any cross-tool session contract. Also the docs give different bases: transcripts use the working-directory path, auto memory uses the git repository. Fusor must keep both derivations separate.

**Difficulty:** low for Fusor's own format; not achievable as a stable contract for reading Claude Code transcripts

**Security:** Transcripts are plaintext and may hold file contents, command output, pastes, the system prompt and tool definitions. Inference: keep files mode 0600 and redact at write time, because the docs describe no redaction for these files.

**Source:** https://code.claude.com/docs/en/sessions.md ; https://code.claude.com/docs/en/claude-directory.md#application-data

### Model aliases and model config

ALIASES. default (clears override, not itself an alias), best, fable, sonnet, opus, haiku, sonnet[1m], opus[1m], opusplan (opus in plan mode, sonnet otherwise). fable[1m] appears in migration text. Subagents also accept inherit.
RESOLUTION BY PROVIDER. Anthropic API: Opus 5.5, Sonnet 5.5, Haiku 5.5. Claude Platform on AWS: Opus 5.5, Sonnet 4.6, Haiku 4.5. Bedrock and Google Cloud: Opus 5.5, Sonnet 4.5, Haiku 4.5. Foundry: Opus 4.6, Sonnet 4.5, Haiku 4.5. fable resolves to Fable 5.1 (Fable 5 in gateway sessions). best uses fable where available, otherwise opus.
OVERRIDES. ANTHROPIC_DEFAULT_{FABLE,OPUS,SONNET,HAIKU}_MODEL; haiku also covers background functionality; modelOverrides maps IDs to provider IDs. Keys: model, availableModels, deniedModels, enforceAvailableModels, modelPicker, fallbackModel, effortLevel, maxEffortLevel, modelSettings, advisorModel. Flags: --model (beats the setting and ANTHROPIC_MODEL), --fallback-model, --effort (low, medium, high, xhigh, max, ultracode; levels depend on model). Hook and rule strings match the literal alias: Agent(model:opus) does not match a full ID.
EDGE. A managed model is a starting default, not a lock. Alias targets change over time.

**Undocumented:** UNDOCUMENTED: how a non-Claude provider should map these aliases. Fusor must define it: for example, opus maps to the lead model and haiku to the sidekick, with an explicit table, because the docs tie aliases to Claude model families only. Effort-to-provider mapping is likewise Fusor's choice.

**Difficulty:** low

**Security:** Inference: a repo-set model or modelOverrides can reroute spend or drop to a weaker model, so show the source at startup. Docs say Claude Code's startup header names the file that set a project or managed model.

**Source:** https://code.claude.com/docs/en/model-config.md

### ~/.claude.json and workspace trust

~/.claude.json holds account details, MCP configs, per-project state and global config keys; created on session start or a subcommand, not on --version or --help. Trust: projects[<path>].hasTrustDialogAccepted, keyed on git root (main checkout root in a worktree), otherwise the start directory. In home the trust is session-only and not written. Nested repositories are not covered by a parent's trust.
UNTRUSTED BEHAVIOUR. Project allow rules and additionalDirectories wait. deny and ask apply. settings.local.json allow rules apply without trust if untracked and .claude is not a symlink; git is run only after trust. In -p and SDK, hooks, the env block, helpers and project skill hooks and allowed-tools are used; project allow rules and additionalDirectories are not (stderr warning); .mcp.json servers connect; headersHelper does not run; subagent frontmatter hooks, inline subagent mcpServers, @skills-dir plugins and repo extraKnownMarketplaces are not used. Skill allowed-tools is never trust-gated in any session. --bg in an untrusted folder prompts or fails with 'Workspace not trusted'.

**Undocumented:** UNDOCUMENTED: whether a third-party tool may read or write trust in this file; the file's complete schema; locking. Fusor must decide whether to honour hasTrustDialogAccepted or keep its own store. Inference: its own store is safer, because a shared flag lets one tool's trust authorize the other's stricter model.

**Difficulty:** medium

**Security:** Direct design conflict: Fusor's rule that trust is checked before anything from a repo loads is stricter than Claude Code's -p behaviour, and also than the universal skill allowed-tools behaviour. Compatibility and the security rule cannot both hold here, so Fusor needs a stated divergence. Inference: choose the stricter rule and print what was skipped.

**Source:** https://code.claude.com/docs/en/permissions.md#what-runs-before-you-trust-a-folder ; https://code.claude.com/docs/en/hooks.md#workspace-trust

### Dependencies on Anthropic-hosted services or subscription login

AUTH ORDER. Cloud provider env, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_API_KEY, apiKeyHelper, CLAUDE_CODE_OAUTH_TOKEN, Anthropic profile and federation, then /login subscription OAuth. A gateway session sits outside and above this list. Storage: macOS Keychain, with fallback ~/.claude/.credentials.json mode 0600; Linux and Windows .credentials.json.
HOSTED OR ACCOUNT-BOUND, as stated in the pages read. Subscription login, /login, setup-token, usage limits and credits, autoContinueAtUsageLimit. Server-managed settings and forceLoginOrgUUID enforcement. claude.ai connectors (mcp__claude_ai_*), synced skills and plugins (syncClaudeAi*, ~/.claude/plugins/synced). Auto mode review (hook docs say the server reviewed the input; availability can be turned off server-side). Advisor tool (server-side). Artifacts. Remote Control and --rc. Cloud sessions, --cloud, --teleport, remote.defaultEnvironmentId, RemoteTrigger and cloud scheduled tasks. PushNotification phone delivery. ShareOnboardingGuide. Team and Enterprise Code Review, ultrareview. Claude Tag and Slack. WebFetch hostname preflight (skipWebFetchPreflight refers to Anthropic reachability). Feature flags fetched from Anthropic gate: claude import and /import, /skill-doctor, /restart on some plans, advisor, MCP tasks, artifact comments, Claude-drafted feedback, cross-machine messaging. /doctor prompt-audit runs via the bundled /claude-api skill.
LOCAL. CLAUDE.md, rules, settings files, hooks, stdio MCP, permission rules, sandbox config, transcripts.

**Undocumented:** UNDOCUMENTED: hosted classifier and advisor APIs for third parties; which server-side WebSearch or fast-mode paths a third-party client could call (not read); whether Fusor can use the marketplace-hosted official plugin set beyond normal git access (a separate area).

**Difficulty:** not applicable for hosted items; low for API key auth

**Security:** Legal page: OAuth is for subscription purchasers using Claude Code and native Anthropic apps. Third-party developers may not offer Claude.ai login in their own applications, route requests through Free, Pro, Max or Ultra credentials for their users, or collect, store or intermediate those credentials or session tokens. Therefore Fusor must not read ~/.claude/.credentials.json, the Keychain entry, CLAUDE_CODE_OAUTH_TOKEN or account fields in ~/.claude.json, even though it parses the rest of ~/.claude. This matches Fusor's own-API-key plan. Inference: apiKeyHelper from user settings stays usable, since it yields the user's own key.

**Source:** https://code.claude.com/docs/en/legal-and-compliance.md ; https://code.claude.com/docs/en/authentication.md ; https://code.claude.com/docs/en/env-vars.md#features-that-need-feature-flag-fetching

### Coverage and limits of this inventory

VERIFIED by reading: memory, settings, settings-reference index, permissions (main sections), permission-modes (start mode, protected paths), hooks (config, I/O, decision control, exit table, trust), mcp (scopes, expansion, approvals), env-vars (names, precedence, flag list), tools-reference (table, several behaviours), cli-reference, sessions, headless, model-config (aliases, env), authentication, legal, managed-settings (paths, tier order), claude-directory.
COUNTS. From the fetched pages using grep on table rows: settings index 248, env-var rows 401, tool rows 46, hook events 33; flag rows 85 before de-duplicating the system-prompt table.
NOT READ. Every per-key settings entry; every env-var row; security.md, auto-mode-config, sandboxing body, sub-agents, skills, plugins, Agent SDK message reference, the settings JSON schema. The hook event table in the first feature entry was extracted from example JSON by a throwaway script, so it can omit prose-only fields.
RULES KEPT. No Claude Code source, leak analysis, binary or npm bundle opened. No installed ~/.claude content used as a source.
SCRATCH. Removed my doc downloads and the extraction script from the session scratchpad. Three other entries remained there that I did not create or inspect, so I left them. The harness also saved two oversized outputs of doc text under ~/.claude/projects/-Users-ccf-git-fusor-code/8ebe48c5-c6d8-4f55-9470-e34e45da2240/tool-results/; that was not my write and I left them.

**Undocumented:** Doc pages change frequently and carry per-version notes, so Fusor should pin a snapshot date in its compatibility table.

**Difficulty:** not applicable

**Security:** Not applicable.

**Source:** https://code.claude.com/docs/llms.txt

### Not portable

- Subscription or Claude.ai login, stored OAuth tokens, Keychain entries and .credentials.json: should not be reproduced. The legal page bars third-party apps from offering this login, routing through those plans for users, or collecting or storing the credentials. Fusor should skip these files when parsing ~/.claude.
- Claude Code transcripts as a read or resume format: docs declare the JSONL entries internal and changing between versions, so Fusor can only offer best-effort import. Native resume should use Fusor's own format, even if stored at a similar path.
- Auto mode's hosted classifier: docs describe server review with no public third-party contract in the pages read. Fusor can accept the mode name and autoMode key but must supply its own reviewer, with different behaviour.
- Advisor tool, MCP tasks gated by fetched flags, Artifact tool, Remote Control, cloud sessions, --cloud and --teleport, RemoteTrigger, ShareOnboardingGuide, PushNotification phone delivery, ultrareview and Code Review: these depend on Anthropic infrastructure or accounts.
- claude.ai connectors (mcp__claude_ai_*) and synced skills and plugins (syncClaudeAiSkills, syncClaudeAiPlugins, ~/.claude/plugins/synced): account-bound. Files already synced to disk could be read, but Inference: they should not be treated as refreshed or policy-backed.
- Server-managed settings and forceLoginOrgUUID enforcement: delivered from claude.ai or a gateway to an authenticated Claude Code session. Fusor can honour local managed files and OS policy, but cannot receive the remote tier. Inference: it should warn, not claim the organization's policy is applied.
- Feature flags fetched from Anthropic: they gate behaviour that the docs do not fully specify per flag, so exact behavioural parity with a given Claude Code version cannot be guaranteed.
- Claude model alias behaviour on non-Anthropic models: aliases are defined in terms of Claude families and provider tables. Fusor can accept the strings but must publish its own mapping.
- Claude Code's exact trust behaviour under -p: should not be reproduced, because it conflicts with Fusor's requirement that trust is checked before anything from a repo loads. Scripts relying on project hooks running untrusted under -p will behave differently.
- The model-specific system prompt, tool descriptions and auto memory save policy: not published as a contract in the pages read, so instruction handling can match but model behaviour will not be identical.
- Mods, Desktop, Cowork, Chrome and iOS Simulator keys: these are product surfaces outside a terminal CLI's file parsing. Inference: Fusor should tolerate and ignore them. Mods were out of this area and were not evaluated.

## Corrections from independent verification

These override the rows above where they differ. 18 of 24 key claims were confirmed as written.

- **Claim:** enabledPlugins merges per id with precedence --add-dir < user < project < local < --settings < managed, so a project true overrides a user false, and only local or managed can then override the project.
  **Correction:** The order and the per-id merge are right (plugins/loading.md lines 157-168). The last clause is wrong: `--settings` (source `flag`) also outranks project, and the claim's own order shows this. Line 172 names `cli flag` as an overriding source. Correct text: only local, --settings or managed can override the project. Also omitted: an --add-dir value only has effect when true (line 161).

- **Claim:** Plugins are copied to ~/.claude/plugins/cache/<marketplace>/<entry-name>/<version>/; the version is manifest, then entry, then source-derived; an unchanged computed version means no update, and old versions are removed 14 days after an .orphaned_at marker.
  **Correction:** Too wide on two points (plugins/loading.md). (1) Not all plugins are copied. Lines ~209-213 load these in place: --plugin-dir and skills-directory plugins, relative-path plugins in a marketplace added from a local path, and command-source plugins in link mode. (2) The version order excludes `command` sources, which always derive from the output hash and ignore the entry version (lines 308, 324). A marketplace hosted on claude.ai uses the version claude.ai records (line 304). The rest is correct: path (line 195), no-update on match (lines 296-298), orphan marker and 14 days (line 227). Addition: the sweep only runs while installed_plugins.json records an install (line 229).

- **Claim:** Injected !`cmd` runs once before the model sees the skill, never prompts, and aborts the entire invocation on a non-allow permission result or a non-zero exit (with a carveout for exit 1 of search and compare commands).
  **Correction:** skills.md line 789 limits the non-allow abort to 'Outside auto mode'. In auto mode (line 791), a command needing approval does not abort: the skill loads and tells Claude to run the command, which goes through auto mode's checks. It still aborts in a forked skill that sets `agent`, or where the shell tool is unavailable. A deny-rule match always aborts (line 787). Correct: runs once, no re-scan (line 729); never prompts (line 787); exit rule and carveout (lines 770-772). The non-zero rule is stated for default bash, and PowerShell has a different carveout set (line 777). A timed-out command moved to the background does not abort (line 763).

- **Claim:** Subagents need name and description; identity comes from name, not the path (plugin agents add <plugin>: and subfolders); priority is managed, --agents, project, user, plugin; plugin agents ignore hooks, mcpServers, permissionMode and initialPrompt.
  **Correction:** 'Need name and description' does not hold for plugin agents. sub-agents.md line 341: a plugin subagent with no `name` or unparseable frontmatter still loads under its filename. plugins/components.md lines 315-326 agree, and give the description `Agent from my-plugin plugin` in the parse-failure case. The requirement holds for project, user, managed and --add-dir files, which are skipped (lines 331-339). Also, for plugin agents `name` replaces only the file-name part of the id, and an agent listed in the manifest `agents` key loses its subfolder names (components.md lines 315-318). Priority order is correct (sub-agents.md lines 160-164). Ignored fields are correct per components.md line 325; sub-agents.md line 234 lists only three, omitting initialPrompt.

- **Claim:** Permission rules evaluate deny, then ask, then allow, first match wins, regardless of specificity. A deny at any scope cannot be overridden. A PreToolUse hook 'allow' cannot defeat a deny or ask rule.
  **Correction:** The first and third sentences are correct (permissions.md lines 56, 632). The second is too wide. Line 766 holds only 'between settings files and command line arguments' (line 770). Line 642: with neither managed settings nor a Team or Enterprise /login as the credential, an installed mod handling `tool.check` can approve a call that a deny rule refuses. So 'no other settings level or CLI flag can allow it' is the accurate wording. This matters for Fusor if it reproduces mods.

- **Claim:** Unknown frontmatter fields must not fail a skill or command: 12 distinct non-table fields occur across the plugin corpus, and docs say Claude Code ignores unrecognized skill fields silently.
  **Correction:** The doc part is right (skills.md line 391), but I count 11, not 12. Across 182 frontmatter blocks in recorded installs (167 skills, 15 commands; the whole cache also gives 11 over 223): context_cost, enhances, globs, hide-from-slash-command-tool, keywords, load_when, summary, tags, tool_access, tools, version. `license` and `metadata` appear in the corpus but are table fields in the current doc (skills.md table lines ~398-417), and counting `license` by mistake would give 12 (my guess at the cause, not verified). Top-level keys were matched with a column-0 regex; no column-0 line failed it, and nothing past the closing --- was printed. Only SKILL.md and commands were counted, because the 12 readable agents added no key outside my from-memory agent field list, which I did not check against the sub-agents.md table.
