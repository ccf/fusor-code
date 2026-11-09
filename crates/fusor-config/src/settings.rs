//! Settings files already in Claude Code format, plus Fusor's own layer, merged by scope.
//!
//! Scalars take the highest scope. Lists concatenate from highest to lowest, deduplicated
//! with the first occurrence kept. Objects merge key by key. When two scopes disagree on
//! a value's type, the higher scope's value stands.
//!
//! Repo files (project, local and Fusor project) are not read at all until the repo is
//! trusted, and even then cannot set endpoints, keys or environment that would redirect
//! or leak credentials: each such key is reported and dropped.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use fusor_protocol::Effort;
use serde_json::{Map, Value};
use url::Url;

use crate::fs::ReadFs;
use crate::paths::ConfigPaths;
use crate::report::{KeyRef, ParseReport};

/// Whether the user has trusted the directory Fusor runs in. Until then nothing
/// repo-derived is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustState {
    Untrusted,
    Trusted,
}

/// Where a setting came from, in precedence order from highest to lowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Managed,
    Flag,
    Local,
    FusorProject,
    Project,
    FusorUser,
    User,
}

impl Scope {
    /// Files supplied by the repo, which a clone controls.
    pub fn is_repo(self) -> bool {
        matches!(self, Self::Local | Self::FusorProject | Self::Project)
    }

    /// Fusor's own files, which also accept `FUSOR_KEYS`.
    pub fn is_fusor_layer(self) -> bool {
        matches!(self, Self::FusorProject | Self::FusorUser)
    }
}

/// Default for `output.capChars`: characters kept per tool result.
pub const DEFAULT_CAP_CHARS: usize = 30_000;

/// Fusor's own keys, accepted only in Fusor-layer files. A trailing `.*` accepts anything
/// below the key.
pub const FUSOR_KEYS: &[&str] = &["output.capChars", "providers.*"];

/// Known keys reported as unsupported in M0, then dropped.
const UNSUPPORTED: &[&str] = &[
    "hooks",
    "statusLine",
    "fileSuggestion",
    "mcpServers",
    "enabledPlugins",
];

/// `env` names a repo file may not set: they move config, home or temp directories.
const REFUSED_REPO_ENV: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "FUSOR_HOME",
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    // Proxies and CA bundles redirect or intercept provider traffic.
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
];

/// Segments that make a variable name secret-named (the plan's definition), so a repo
/// cannot swap in its own provider key.
const SECRET_SEGMENTS: &[&str] = &[
    "KEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "CREDENTIALS",
    "PRIVATE",
];

/// Keys that must hold a list of strings.
const RULE_LISTS: &[&str] = &[
    "permissions.allow",
    "permissions.ask",
    "permissions.deny",
    "permissions.additionalDirectories",
];

/// Known keys whose children are free-form, so must be objects.
const MAP_KEYS: &[&str] = &["env"];

/// The known-key list: the settings-key index of the config-format inventory, as dotted
/// paths. A parent of a listed path is known too; a listed path with no listed children
/// is a leaf, and anything below it is accepted.
const KNOWN_KEYS: &[&str] = &[
    "$schema",
    // Managed only.
    "allowAllClaudeAiMcps",
    "allowClaudeInChromeWithManagedMcp",
    "allowedChannelPlugins",
    "allowedProviders",
    "allowManagedHooksOnly",
    "allowManagedMcpServersOnly",
    "allowManagedPermissionRulesOnly",
    "availableModelsMatch",
    "blockedMarketplaces",
    "browserExternalPageTools",
    "channelsEnabled",
    "claudeMd",
    "deniedModels",
    "disableBrowserExternalNavigation",
    "disableCommandPluginSources",
    "disableDesktopLocalSessions",
    "disableMobileSimulatorTools",
    "disableSideloadFlags",
    "forceRemoteSettingsRefresh",
    "gatewayInternalNetworks",
    "managedMcpServers",
    "managedSourcesBehavior",
    "modelPricing",
    "parentSettingsBehavior",
    "pluginSuggestionMarketplaces",
    "pluginTrustMessage",
    "policyHelper.path",
    "policyHelper.timeoutMs",
    "policyHelper.refreshIntervalMs",
    "requiredMaximumVersion",
    "requiredMinimumVersion",
    "sandbox.bwrapPath",
    "sandbox.socatPath",
    "sandbox.filesystem.allowManagedReadPathsOnly",
    "sandbox.network.allowManagedDomainsOnly",
    "sshHostAllowlist",
    "strictKnownMarketplaces",
    "strictPluginOnlyCustomization.skills",
    "strictPluginOnlyCustomization.agents",
    "strictPluginOnlyCustomization.hooks",
    "strictPluginOnlyCustomization.mcp",
    "wslInheritsWindowsSettings",
    // User or managed.
    "appendPlugins",
    "askUserQuestionTimeout",
    "autoContinueAtUsageLimit",
    "autoMode.classifyAllShell",
    "axScreenReader",
    "bashEditDiffEnabled",
    "desktopSessionCleanupPeriodDays",
    "dialogExpiry",
    "feedbackDrafts",
    "footerLinksRegexes",
    "forceLoginGatewayUrl",
    "modelPicker",
    "pluginConfigs",
    "prependPlugins",
    "processWrapper",
    "sandbox.allowAppleEvents",
    "sandbox.allowNestedUserNamespaces",
    "sandbox.credentials.allowPlaintextInject",
    "sandbox.credentials.awsPairs",
    "sandbox.credentials.sigv4",
    "sandbox.filesystem.disabled",
    "sandbox.network.strictAllowlist",
    "sandbox.network.tlsTerminate",
    "sandbox.ripgrep",
    "skipAutoPermissionPrompt",
    "spellcheck",
    "sshConfigs",
    "sshHostCommands",
    "vimInsertModeRemaps",
    // User, local or managed.
    "skipDangerousModePermissionPrompt",
    "syncClaudeAiPlugins",
    "syncClaudeAiSkills",
    "useAutoModeDuringPlan",
    // User.
    "worktree.location",
    // Model.
    "advisorModel",
    "alwaysThinkingEnabled",
    "availableModels",
    "effortLevel",
    "enforceAvailableModels",
    "fallbackModel",
    "fastMode",
    "fastModePerSessionOptIn",
    "language",
    "maxEffortLevel",
    "model",
    "modelOverrides",
    "modelSettings",
    "outputStyle",
    "promptCacheTtl",
    "showThinkingSummaries",
    "subagentPromptCacheTtl",
    "switchModelsOnFlag",
    "ultracode",
    // Permissions.
    "disableAutoMode",
    "permissions.allow",
    "permissions.ask",
    "permissions.deny",
    "permissions.additionalDirectories",
    "permissions.blockReadsOutsideWorkingDirectories",
    "permissions.blockWritesOutsideWorkingDirectories",
    "permissions.defaultMode",
    "permissions.disableBypassPermissionsMode",
    "permissions.disableAutoMode",
    // Sandbox.
    "sandbox.enabled",
    "sandbox.failIfUnavailable",
    "sandbox.autoAllowBashIfSandboxed",
    "sandbox.excludedCommands",
    "sandbox.allowUnsandboxedCommands",
    "sandbox.ignoreViolations",
    "sandbox.enableWeakerNestedSandbox",
    "sandbox.enableWeakerNetworkIsolation",
    "sandbox.credentials.files",
    "sandbox.credentials.envVars",
    "sandbox.filesystem.allowWrite",
    "sandbox.filesystem.denyWrite",
    "sandbox.filesystem.denyRead",
    "sandbox.filesystem.allowRead",
    "sandbox.network.allowUnixSockets",
    "sandbox.network.allowAllUnixSockets",
    "sandbox.network.allowLocalBinding",
    "sandbox.network.allowMachLookup",
    "sandbox.network.allowedDomains",
    "sandbox.network.deniedDomains",
    "sandbox.network.httpProxyPort",
    "sandbox.network.socksProxyPort",
    // Memory and context.
    "autoCompactEnabled",
    "autoCompactWindow",
    "autoMemoryDirectory",
    "autoMemoryEnabled",
    "bashOutputMaxChars",
    "claudeMdExcludes",
    "env",
    "fileCheckpointingEnabled",
    "idleCompaction",
    "plansDirectory",
    "skillListingBudgetFraction",
    "skillListingMaxDescChars",
    // Interface.
    "autoScrollEnabled",
    "companyAnnouncements",
    "defaultShell",
    "editorMode",
    "emojiCompletionEnabled",
    "fileSuggestion",
    "keybindingFlavor",
    "maxProseWidth",
    "prefersReducedMotion",
    "promptSuggestionEnabled",
    "respectGitignore",
    "respondToBashCommands",
    "showClearContextOnPlanAccept",
    "showTurnDuration",
    "spinnerTipsEnabled",
    "spinnerTipsOverride",
    "spinnerVerbs",
    "statusLine",
    "subagentStatusLine",
    "syntaxHighlightingDisabled",
    "terminalProgressBarEnabled",
    "terminalTitleFromRename",
    "theme",
    "timeFormat",
    "timeZone",
    "tui",
    "verbose",
    "viewMode",
    "voice",
    "voiceEnabled",
    "wheelScrollAccelerationEnabled",
    // Git.
    "attribution.commit",
    "attribution.pr",
    "attribution.sessionUrl",
    "includeCoAuthoredBy",
    "includeGitInstructions",
    "prUrlTemplate",
    // Hooks and workflows.
    "allowedHttpHookUrls",
    "disableAllHooks",
    "disableWorkflows",
    "enableWorkflows",
    "hooks",
    "httpHookAllowedEnvVars",
    "workflowKeywordTriggerEnabled",
    "workflowSizeGuideline",
    // Plugins and skills.
    "disableBundledSkills",
    "disableSkillShellExecution",
    "enabledPlugins",
    "extraKnownMarketplaces",
    "skillOverrides",
    // MCP.
    "allowedMcpServers",
    "deniedMcpServers",
    "disableClaudeAiConnectors",
    "disabledMcpjsonServers",
    "enableAllProjectMcpServers",
    "enabledMcpjsonServers",
    // Agents and worktrees.
    "agent",
    "crossSessionInbound",
    "disableAgentView",
    "isolatePeerMachines",
    "teammateMode",
    "worktree.baseRef",
    "worktree.symlinkDirectories",
    "worktree.sparsePaths",
    "worktree.bgIsolation",
    // Remote and notifications.
    "agentPushNotifEnabled",
    "awaySummaryEnabled",
    "disableArtifact",
    "disableDeepLinkRegistration",
    "disableRemoteControl",
    "enableArtifact",
    "inputNeededNotifEnabled",
    "preferredNotifChannel",
    "remote.defaultEnvironmentId",
    "remoteControlAtStartup",
    // Auth.
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    // Updates.
    "autoUpdatesChannel",
    "minimumVersion",
    // Privacy.
    "cleanupPeriodDays",
    "feedbackSurveyRate",
    "skipWebFetchPreflight",
];

/// The anchor for a permission rule: `/path` rules resolve against `base_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleOrigin {
    pub scope: Scope,
    pub base_dir: PathBuf,
}

/// Permission rules from every scope, highest first, deduplicated by rule text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionSettings {
    pub allow: Vec<(String, RuleOrigin)>,
    pub ask: Vec<(String, RuleOrigin)>,
    pub deny: Vec<(String, RuleOrigin)>,
    pub default_mode: Option<String>,
}

/// The merged settings.
#[derive(Debug, Clone, PartialEq)]
pub struct MergedSettings {
    pub value: Value,
    /// For each JSON pointer in `value`, the scope and file it came from. A list's pointer
    /// names the highest scope that contributed to it.
    pub sources: BTreeMap<String, (Scope, PathBuf)>,
    permissions: PermissionSettings,
}

impl MergedSettings {
    pub fn permissions(&self) -> PermissionSettings {
        let mut perms = self.permissions.clone();
        perms.default_mode = self
            .value
            .pointer("/permissions/defaultMode")
            .and_then(Value::as_str)
            .map(str::to_owned);
        perms
    }

    /// The `env` block. Entries whose value is not a string are skipped.
    pub fn env(&self) -> BTreeMap<String, String> {
        self.value
            .get("env")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect()
    }

    pub fn model(&self) -> Option<String> {
        self.value.get("model")?.as_str().map(str::to_owned)
    }

    /// From `effortLevel`. An unrecognised level reads as unset.
    pub fn effort(&self) -> Option<Effort> {
        serde_json::from_value(self.value.get("effortLevel")?.clone()).ok()
    }

    /// From `output.capChars`; a missing, zero or non-integer value gives the default.
    pub fn cap_chars(&self) -> usize {
        self.value
            .pointer("/output/capChars")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(DEFAULT_CAP_CHARS)
    }

    /// From `providers.anthropic.baseUrl`, honoured only from `~/.fusor/settings.json`.
    /// Only an `http` or `https` URL counts.
    pub fn provider_base_url(&self) -> Option<Url> {
        const POINTER: &str = "/providers/anthropic/baseUrl";
        if self.sources.get(POINTER)?.0 != Scope::FusorUser {
            return None;
        }
        let url = Url::parse(self.value.pointer(POINTER)?.as_str()?).ok()?;
        matches!(url.scheme(), "http" | "https").then_some(url)
    }
}

/// One settings file, sanitised, ready to merge.
struct Layer {
    scope: Scope,
    file: PathBuf,
    base_dir: PathBuf,
    value: Map<String, Value>,
}

/// Reads, sanitises and merges every settings file. Nothing here fails: unreadable files
/// and dropped keys go in the report and the other layers still apply.
pub fn load_settings(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
) -> (MergedSettings, ParseReport) {
    let mut report = ParseReport::default();
    let mut files: Vec<(Scope, PathBuf, PathBuf)> = Vec::new();

    if let Some(dir) = &paths.managed_dir {
        // Drop-ins apply over the base file, later names over earlier ones.
        let mut drop_ins = managed_drop_ins(fs, &dir.join("managed-settings.d"), &mut report);
        drop_ins.reverse();
        for file in drop_ins {
            files.push((Scope::Managed, file, dir.clone()));
        }
        files.push((
            Scope::Managed,
            dir.join("managed-settings.json"),
            dir.clone(),
        ));
    }
    if let Some(flag) = flag_file {
        let base = flag.parent().unwrap_or(Path::new("/")).to_path_buf();
        files.push((Scope::Flag, flag.to_path_buf(), base));
    }
    let root = &paths.project_root;
    if trust == TrustState::Trusted {
        files.push((
            Scope::Local,
            root.join(".claude/settings.local.json"),
            root.clone(),
        ));
        files.push((
            Scope::FusorProject,
            root.join(".fusor/settings.json"),
            root.clone(),
        ));
        files.push((
            Scope::Project,
            root.join(".claude/settings.json"),
            root.clone(),
        ));
    }
    files.push((
        Scope::FusorUser,
        paths.fusor_dir.join("settings.json"),
        paths.fusor_dir.clone(),
    ));
    files.push((
        Scope::User,
        paths.claude_dir.join("settings.json"),
        paths.claude_dir.clone(),
    ));

    let mut layers = Vec::new();
    for (scope, file, base_dir) in files {
        let required = scope == Scope::Flag;
        let Some(mut value) = read_object(fs, &file, required, &mut report) else {
            continue;
        };
        sanitise(&mut value, scope, &file, &mut report);
        layers.push(Layer {
            scope,
            file,
            base_dir,
            value,
        });
    }
    (merge(layers), report)
}

fn managed_drop_ins(fs: &dyn ReadFs, dir: &Path, report: &mut ParseReport) -> Vec<PathBuf> {
    let mut entries = match fs.read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            report.file_errors.push((dir.to_path_buf(), e.to_string()));
            return Vec::new();
        }
    };
    entries.retain(|p| {
        p.extension().is_some_and(|e| e == "json")
            && p.file_name()
                .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
    });
    entries.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    entries
}

/// Reads `file` as a JSON object. A missing file is skipped unless `required`.
fn read_object(
    fs: &dyn ReadFs,
    file: &Path,
    required: bool,
    report: &mut ParseReport,
) -> Option<Map<String, Value>> {
    let bytes = match fs.read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !required => return None,
        Err(e) => {
            report.file_errors.push((file.to_path_buf(), e.to_string()));
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(map)) => Some(map),
        Ok(_) => {
            report
                .file_errors
                .push((file.to_path_buf(), "not a JSON object".to_string()));
            None
        }
        Err(e) => {
            report
                .file_errors
                .push((file.to_path_buf(), format!("invalid JSON: {e}")));
            None
        }
    }
}

/// Drops refused, unsupported, unknown and mistyped keys from one file, reporting each.
fn sanitise(value: &mut Map<String, Value>, scope: Scope, file: &Path, report: &mut ParseReport) {
    let key_ref = |pointer: String| KeyRef {
        file: file.to_path_buf(),
        pointer,
    };
    if scope.is_repo() {
        for name in ["apiKeyHelper", "sandbox", "providers"] {
            if let Some(v) = value.remove(name) {
                let mut leaves = Vec::new();
                leaf_pointers(&format!("/{}", escape(name)), &v, &mut leaves);
                report
                    .refused_repo_keys
                    .extend(leaves.into_iter().map(key_ref));
            }
        }
        if let Some(Value::Object(env)) = value.get_mut("env") {
            let refused: Vec<String> = env
                .keys()
                .filter(|k| is_refused_repo_env(k))
                .cloned()
                .collect();
            for name in refused {
                env.remove(&name);
                report
                    .refused_repo_keys
                    .push(key_ref(format!("/env/{}", escape(&name))));
            }
        }
    }
    for name in UNSUPPORTED {
        if value.remove(*name).is_some() {
            report.unsupported.push(key_ref(format!("/{name}")));
        }
    }
    let known = Known::new(scope.is_fusor_layer());
    check_keys(value, "", "", &known, file, report);
}

fn is_refused_repo_env(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    REFUSED_REPO_ENV.contains(&name.as_str())
        || name.starts_with("XDG_")
        || name.ends_with("BASE_URL")
        || name.ends_with("APIKEY")
        || name.split('_').any(|seg| SECRET_SEGMENTS.contains(&seg))
}

/// The known-key list for one file, as dotted paths.
struct Known {
    keys: Vec<String>,
}

impl Known {
    fn new(fusor_layer: bool) -> Self {
        let fusor = FUSOR_KEYS.iter().filter(|_| fusor_layer);
        let keys = KNOWN_KEYS
            .iter()
            .chain(fusor)
            .map(|k| k.strip_suffix(".*").unwrap_or(k).to_string())
            .collect();
        Self { keys }
    }

    fn is_known(&self, path: &str) -> bool {
        self.keys
            .iter()
            .any(|k| k == path || self.is_parent_of(path, k))
    }

    fn is_parent(&self, path: &str) -> bool {
        self.keys.iter().any(|k| self.is_parent_of(path, k))
    }

    fn is_parent_of(&self, path: &str, key: &str) -> bool {
        key.strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('.'))
    }
}

/// Walks one object level: drops unknown keys and values of the wrong shape.
fn check_keys(
    obj: &mut Map<String, Value>,
    path: &str,
    pointer: &str,
    known: &Known,
    file: &Path,
    report: &mut ParseReport,
) {
    let mut drop = Vec::new();
    for (k, v) in obj.iter_mut() {
        let child_path = if path.is_empty() {
            k.clone()
        } else {
            format!("{path}.{k}")
        };
        let child_pointer = format!("{pointer}/{}", escape(k));
        if !known.is_known(&child_path) {
            report.unknown_keys.push(KeyRef {
                file: file.to_path_buf(),
                pointer: child_pointer,
            });
            drop.push(k.clone());
            continue;
        }
        let mut wrong_type = |expected: &str| {
            report.file_errors.push((
                file.to_path_buf(),
                format!("{child_pointer}: expected {expected}; entry skipped"),
            ));
        };
        if known.is_parent(&child_path) || MAP_KEYS.contains(&child_path.as_str()) {
            match v {
                Value::Object(child) if known.is_parent(&child_path) => {
                    check_keys(child, &child_path, &child_pointer, known, file, report)
                }
                Value::Object(_) => {}
                _ => {
                    wrong_type("an object");
                    drop.push(k.clone());
                }
            }
        } else if RULE_LISTS.contains(&child_path.as_str()) {
            match v {
                Value::Array(items) if items.iter().all(Value::is_string) => {}
                Value::Array(items) => {
                    wrong_type("a list of strings");
                    items.retain(Value::is_string);
                }
                _ => {
                    wrong_type("a list of strings");
                    drop.push(k.clone());
                }
            }
        }
    }
    for k in drop {
        obj.remove(&k);
    }
}

/// Pointers to every leaf under `v` (an empty object counts as a leaf).
fn leaf_pointers(pointer: &str, v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) if !map.is_empty() => {
            for (k, child) in map {
                leaf_pointers(&format!("{pointer}/{}", escape(k)), child, out);
            }
        }
        _ => out.push(pointer.to_string()),
    }
}

/// Escapes one JSON pointer segment.
fn escape(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn merge(layers: Vec<Layer>) -> MergedSettings {
    let mut value = Map::new();
    let mut sources = BTreeMap::new();
    let mut permissions = PermissionSettings::default();
    for layer in layers {
        let origin = RuleOrigin {
            scope: layer.scope,
            base_dir: layer.base_dir.clone(),
        };
        let perms = layer.value.get("permissions");
        for (name, list) in [
            ("allow", &mut permissions.allow),
            ("ask", &mut permissions.ask),
            ("deny", &mut permissions.deny),
        ] {
            let rules = perms
                .and_then(|p| p.get(name))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            for rule in rules {
                if !list.iter().any(|(r, _)| r == rule) {
                    list.push((rule.to_string(), origin.clone()));
                }
            }
        }
        let source = (layer.scope, layer.file);
        merge_object(&mut value, layer.value, "", &source, &mut sources);
    }
    MergedSettings {
        value: Value::Object(value),
        sources,
        permissions,
    }
}

/// Merges a lower-scope object into `acc`, which holds the higher scopes so far.
fn merge_object(
    acc: &mut Map<String, Value>,
    lower: Map<String, Value>,
    pointer: &str,
    source: &(Scope, PathBuf),
    sources: &mut BTreeMap<String, (Scope, PathBuf)>,
) {
    for (k, mut v) in lower {
        let child_pointer = format!("{pointer}/{}", escape(&k));
        match (acc.get_mut(&k), &mut v) {
            (None, _) => {
                dedupe_lists(&mut v);
                record(&child_pointer, &v, source, sources);
                acc.insert(k, v);
            }
            (Some(Value::Object(a)), Value::Object(b)) => {
                merge_object(a, std::mem::take(b), &child_pointer, source, sources)
            }
            (Some(Value::Array(a)), Value::Array(b)) => {
                for item in b.drain(..) {
                    if !a.contains(&item) {
                        a.push(item);
                    }
                }
            }
            // A scalar, or a type clash: the higher scope's value stands.
            _ => {}
        }
    }
}

fn dedupe_lists(v: &mut Value) {
    match v {
        Value::Array(items) => {
            let mut seen: Vec<Value> = Vec::with_capacity(items.len());
            for item in items.drain(..) {
                if !seen.contains(&item) {
                    seen.push(item);
                }
            }
            *items = seen;
        }
        Value::Object(map) => map.values_mut().for_each(dedupe_lists),
        _ => {}
    }
}

/// Records `source` for `pointer` and every pointer below it.
fn record(
    pointer: &str,
    v: &Value,
    source: &(Scope, PathBuf),
    sources: &mut BTreeMap<String, (Scope, PathBuf)>,
) {
    sources
        .entry(pointer.to_string())
        .or_insert_with(|| source.clone());
    if let Value::Object(map) = v {
        for (k, child) in map {
            record(&format!("{pointer}/{}", escape(k)), child, source, sources);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_base_url_from(scope: Scope) -> MergedSettings {
        let pointer = "/providers/anthropic/baseUrl".to_string();
        MergedSettings {
            value: serde_json::json!({ "providers": { "anthropic": { "baseUrl": "https://x.example" } } }),
            sources: BTreeMap::from([(pointer, (scope, PathBuf::from("/f")))]),
            permissions: PermissionSettings::default(),
        }
    }

    #[test]
    fn provider_base_url_getter_checks_the_source_scope() {
        // Loading already drops `providers` everywhere but ~/.fusor; the getter checks again.
        for scope in [
            Scope::Managed,
            Scope::Flag,
            Scope::FusorProject,
            Scope::User,
        ] {
            assert_eq!(
                with_base_url_from(scope).provider_base_url(),
                None,
                "{scope:?}"
            );
        }
        assert!(
            with_base_url_from(Scope::FusorUser)
                .provider_base_url()
                .is_some()
        );
    }

    #[test]
    fn provider_base_url_must_be_http() {
        let mut merged = with_base_url_from(Scope::FusorUser);
        merged.value = serde_json::json!({ "providers": { "anthropic": { "baseUrl": "file:///etc/passwd" } } });
        assert_eq!(merged.provider_base_url(), None);
    }
}
