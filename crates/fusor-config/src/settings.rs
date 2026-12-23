//! Fusor settings and Claude Code permission rules, merged by scope.
//!
//! Scalars take the highest scope. Lists concatenate from highest to lowest, deduplicated
//! with the first occurrence kept. Objects merge key by key. When two scopes disagree on
//! a value's type, the higher scope's value stands.
//!
//! Only the trust question inspects repo settings before trust. Even once trusted,
//! repo files cannot set endpoints, keys or environment that would redirect
//! or leak credentials: each such key is reported and dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fusor_protocol::{AgentRole, CacheIntent, CacheTier, Effort, TierFamily};
use serde_json::{Map, Value};
use url::Url;

use crate::fs::ReadFs;
use crate::paths::ConfigPaths;
use crate::report::{KeyRef, ParseReport};

/// Until the user trusts the directory, `load_settings` skips all repo files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustState {
    Untrusted,
    Trusted,
}

/// Where a setting came from, in precedence order from highest to lowest.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Scope {
    Managed,
    Flag,
    FusorLocal,
    Local,
    FusorProject,
    Project,
    FusorUser,
    User,
}

impl Scope {
    /// Files supplied by the repo, which a clone controls.
    pub fn is_repo(self) -> bool {
        self.folder_file().is_some()
    }

    /// The path relative to the repository root, for a folder scope.
    pub fn folder_file(self) -> Option<&'static str> {
        PROJECT_SETTINGS_FILES
            .iter()
            .find_map(|&(scope, file)| (scope == self).then_some(file))
    }

    /// Fusor's own files, which also accept `FUSOR_KEYS`.
    pub fn is_fusor_layer(self) -> bool {
        matches!(
            self,
            Self::FusorLocal | Self::FusorProject | Self::FusorUser
        )
    }

    fn is_claude_layer(self) -> bool {
        matches!(self, Self::Local | Self::Project | Self::User)
    }
}

/// Default for `output.capChars`: characters kept per tool result.
pub const DEFAULT_CAP_CHARS: usize = 30_000;

/// Default for `providers.maxWaitMinutes`: how long the lead waits out a rate limit.
pub const DEFAULT_MAX_WAIT_MINUTES: u64 = 60;

/// The range `autoCompactWindow` is clamped to, in tokens.
const AUTO_COMPACT_WINDOW: (u64, u64) = (100_000, 1_000_000);

/// Model alias names and their corresponding environment overrides.
pub const MODEL_ALIASES: [(&str, &str); 4] = [
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
];

// An override is a literal Anthropic ID, even when it contains a colon
// or slash. The provider checks for reserved aliases at resolution time.
fn alias_id(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control())
    })
}

/// Fusor's own keys. Policy and `--settings` also accept the role settings and aliases.
/// A trailing `.*` accepts anything below the key.
pub const FUSOR_KEYS: &[&str] = &[
    "updateCheck",
    "launchBanner",
    "attribution.commit",
    "attribution.pr",
    "output.capChars",
    "providers.*",
    "lead.model",
    "sidekick.model",
    "critic.model",
    "critic.depth",
    "critic.timeoutSeconds",
    "critic.contextPercent",
    "critic.rounds",
    "critic.maxFindings",
    "critic.maxProblemChars",
    "pairEffort",
    "modelAliases.*",
    "importedFolders.*",
    "skills.*",
    "extensions.skillShell",
    "sidekick.keepRemoteCredentials",
    "profile.level",
    // Fusor's sandbox, honoured only from `~/.fusor/settings.json` (Ruling S38).
    "sandbox.enabled",
    "sandbox.network.allowedHosts",
    "sandbox.readPaths",
    "sandbox.env",
];

/// Fusor's own sandbox keys, the only `sandbox` keys any layer keeps (Ruling S38).
const FUSOR_SANDBOX_KEYS: &[&[&str]] = &[
    &["enabled"],
    &["network", "allowedHosts"],
    &["readPaths"],
    &["env"],
];

/// Known keys reported as unsupported in M0, then dropped.
const UNSUPPORTED: &[&str] = &[
    "hooks",
    "statusLine",
    "fileSuggestion",
    "mcpServers",
    "enabledPlugins",
    "subagentStatusLine",
];

/// Keys no repo file may set, whatever scope the index allows: command-running and
/// credential helpers, endpoints, the sandbox, the output cap and the permission safety
/// switches. Only user, managed and `--settings` files set these. A listed key refuses
/// everything below it.
const REPO_REFUSED_KEYS: &[&str] = &[
    "skills",
    "extensions",
    "updateCheck",
    "launchBanner",
    "autoCompactBackgroundEnabled",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "subagentStatusLine",
    "sandbox",
    "providers",
    "fallbackModel",
    "advisorModel",
    "modelOverrides",
    "modelAliases",
    "importedFolders",
    "output.capChars",
    "critic.depth",
    "critic.timeoutSeconds",
    "critic.contextPercent",
    "critic.rounds",
    "critic.maxFindings",
    "critic.maxProblemChars",
    // Hands remote credentials to sidekicks (Ruling 16).
    "sidekick.keepRemoteCredentials",
    "skipDangerousModePermissionPrompt",
    "disableAutoMode",
    "permissions.disableAutoMode",
    "permissions.disableBypassPermissionsMode",
    "permissions.blockReadsOutsideWorkingDirectories",
    "permissions.blockWritesOutsideWorkingDirectories",
    "permissions.additionalDirectories",
    // Write primitives into a directory the repo would choose.
    "autoMemoryDirectory",
    "plansDirectory",
];

/// The only `permissions.defaultMode` values a repo file may set, compared exactly but
/// ignoring ASCII case. Anything else from a repo (`bypassPermissions`, `auto`, a padded
/// or unknown value) is refused, so it cannot mask the user's mode.
pub(crate) const REPO_ALLOWED_MODES: &[&str] = &["default", "acceptEdits", "plan", "dontAsk"];

/// `env` names a repo file may not set: they move config, home or temp directories. Names
/// starting `XDG_` or `OTEL_`, ending `BASE_URL`, `API_BASE` or `_MODEL`, containing `ENDPOINT_URL`,
/// secret-named ones, and the proxy, TLS-trust, client-certificate and provider-switch
/// families in `is_refused_repo_env` are refused as well.
const REFUSED_REPO_ENV: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "FUSOR_HOME",
    "FUSOR_TASKS_DIR",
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
    "NO_PROXY",
    // TLS verification and code injected into Node processes.
    "NODE_TLS_REJECT_UNAUTHORIZED",
    "NODE_OPTIONS",
    "CLAUDE_CODE_TMPDIR",
    // Sent with every provider request.
    "ANTHROPIC_CUSTOM_HEADERS",
];

/// Segments that make a variable name secret-named (the plan's definition), so a repo
/// cannot swap in its own provider key and a child process never inherits one.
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

/// Whether the environment variable `name` is secret-named: any `_`-separated segment of
/// its uppercased form is `KEY`, `SECRET`, `TOKEN`, `PASSWORD`, `PASSWD`, `CREDENTIAL`,
/// `CREDENTIALS` or `PRIVATE`, or it ends in `APIKEY` or `_HEADERS` (header variables such
/// as `ANTHROPIC_CUSTOM_HEADERS` and `OTEL_EXPORTER_OTLP_HEADERS` carry credentials).
///
/// The one definition: repo settings refuse these names and child processes never get them.
pub fn is_secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.ends_with("APIKEY")
        || upper.ends_with("_HEADERS")
        || upper.split('_').any(|s| SECRET_SEGMENTS.contains(&s))
}

/// Keys that must hold a list of strings.
const RULE_LISTS: &[&str] = &[
    "permissions.allow",
    "permissions.ask",
    "permissions.deny",
    "permissions.additionalDirectories",
    "sandbox.network.allowedHosts",
    "sandbox.readPaths",
    "sandbox.env",
];

/// Known keys whose children are free-form names, each holding a string.
const MAP_KEYS: &[&str] = &["env", "modelAliases"];

/// The known-key list: the settings-key index of the config-format inventory, as dotted
/// paths, split by the scopes the index allows. A parent of a listed path is known too; a
/// listed path with no listed children is a leaf, and anything below it is accepted.
const KNOWN_KEY_LISTS: &[&[&str]] = &[
    MANAGED_ONLY_KEYS,
    USER_OR_MANAGED_KEYS,
    USER_LOCAL_OR_MANAGED_KEYS,
    USER_ONLY_KEYS,
    ANY_SCOPE_KEYS,
];

/// Settable only in managed settings. Refused from repo files.
const MANAGED_ONLY_KEYS: &[&str] = &[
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
];

/// Settable in user or managed settings. Refused from repo files.
const USER_OR_MANAGED_KEYS: &[&str] = &[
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
    "maxBudgetUsd",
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
];

/// Settable in user, local or managed settings. Refused from the shared repo files.
const USER_LOCAL_OR_MANAGED_KEYS: &[&str] = &[
    "skipDangerousModePermissionPrompt",
    "syncClaudeAiPlugins",
    "syncClaudeAiSkills",
    "useAutoModeDuringPlan",
];

/// Settable in user settings only. Refused from repo files.
const USER_ONLY_KEYS: &[&str] = &["worktree.location"];

/// Settable in any settings file, subject to `REPO_REFUSED_KEYS`.
const ANY_SCOPE_KEYS: &[&str] = &[
    "$schema",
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

/// How the first interactive chat opens, from the user's Fusor settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LaunchBanner {
    #[default]
    Animated,
    Static,
    Off,
}

impl LaunchBanner {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "animated" => Some(Self::Animated),
            "static" => Some(Self::Static),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The anchor for a permission rule: `/path` rules resolve against `base_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleOrigin {
    pub scope: Scope,
    pub base_dir: PathBuf,
}

/// Permission rules from every scope, highest first, deduplicated by rule text and anchor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionSettings {
    pub allow: Vec<(String, RuleOrigin)>,
    pub ask: Vec<(String, RuleOrigin)>,
    pub deny: Vec<(String, RuleOrigin)>,
    pub default_mode: Option<String>,
}

/// Fusor's sandbox settings, read from `~/.fusor/settings.json` only (Ruling S38).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxSettings {
    /// `sandbox.enabled`: the switch `fusor sandbox on` sets.
    pub enabled: bool,
    /// `sandbox.network.allowedHosts`: the hosts the proxy lets sandboxed commands reach.
    pub allowed_hosts: Vec<String>,
    /// `sandbox.readPaths`: extra absolute roots sandboxed commands may read.
    pub read_paths: Vec<PathBuf>,
    /// `sandbox.env`: names of variables passed into the sandbox (never secret-named ones;
    /// the sandbox's environment applies that).
    pub env: Vec<String>,
    /// `sandbox` is set but is not an object, or `sandbox.enabled` is set but is not a
    /// boolean. The user may have meant it on, so whatever reads the switch treats this as
    /// on and refuses the run: fail closed.
    pub invalid: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CachePin {
    intent: CacheIntent,
    /// Retained only to explain a fallback when the model lacks the named tier.
    named: Option<CacheTier>,
}

/// The user's `providers.openai.auth`. A missing file or omitted setting
/// gives `Auto`. A file that could not be loaded gives `Unreadable`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OpenAiAuthChoice {
    #[default]
    Auto,
    ChatGpt,
    ApiKey,
    Invalid,
    Unreadable,
}

/// OpenAI access settings from the user's Fusor file alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenAiSettings {
    pub auth: OpenAiAuthChoice,
    /// An unreadable file or any `baseUrl`, even null or invalid, prevents plan access.
    pub base_url_set: bool,
}

impl OpenAiSettings {
    fn read(value: &Map<String, Value>) -> Self {
        let Some(openai) = value.get("providers").and_then(|p| p.get("openai")) else {
            return Self::default();
        };
        let auth = match openai.get("auth") {
            None => OpenAiAuthChoice::Auto,
            Some(Value::String(s)) if s == "chatgpt" => OpenAiAuthChoice::ChatGpt,
            Some(Value::String(s)) if s == "apiKey" => OpenAiAuthChoice::ApiKey,
            Some(_) => OpenAiAuthChoice::Invalid,
        };
        Self {
            auth,
            base_url_set: openai.get("baseUrl").is_some(),
        }
    }
}

/// A launch choice with the exact file and JSON pointer that supplied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting<'a, T> {
    pub value: T,
    pub scope: Scope,
    pub file: &'a Path,
    pub pointer: &'static str,
}

/// A higher file can mask a model, rule or mode in the merged object
/// even when the lower choice applies.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileChoice {
    value: String,
    source: (Scope, PathBuf),
    pointer: &'static str,
    /// From this folder's entry in `importedFolders`.
    imported: bool,
}

/// A choice a chat can save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    LeadModel,
    SidekickModel,
    CriticModel,
    LeadEffort,
    SidekickEffort,
}

impl FileChoice {
    fn setting(&self) -> Setting<'_, &str> {
        Setting {
            value: &self.value,
            scope: self.source.0,
            file: &self.source.1,
            pointer: self.pointer,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct RoleChoices {
    lead: Vec<FileChoice>,
    sidekick: Vec<FileChoice>,
    critic: Vec<FileChoice>,
    lead_effort: Vec<FileChoice>,
    sidekick_effort: Vec<FileChoice>,
}

impl RoleChoices {
    /// Compare spellings within a file before merging.
    fn from_layers(layers: &[Layer]) -> Self {
        let mut choices = Self::default();
        for layer in layers {
            let value = &layer.value;
            let role = |name: &str| value.get(name)?.get("model")?.as_str();
            if let Some(model) = role("lead") {
                choices.lead.push(layer.choice("/lead/model", model));
            } else if let Some(model) = value.get("model").and_then(Value::as_str) {
                choices.lead.push(layer.choice("/model", model));
            }
            if let Some(model) = role("sidekick") {
                choices
                    .sidekick
                    .push(layer.choice("/sidekick/model", model));
            }
            if let Some(model) = role("critic") {
                choices.critic.push(layer.choice("/critic/model", model));
            }
            let effort = |key: &str| value.get(key).and_then(Value::as_str);
            if let Some(both) = effort("pairEffort") {
                let choice = layer.choice("/pairEffort", both);
                choices.lead_effort.push(choice.clone());
                choices.sidekick_effort.push(choice);
            } else if let Some(lead) = effort("effortLevel") {
                choices.lead_effort.push(layer.choice("/effortLevel", lead));
            }
        }
        choices
    }
}

/// The merged settings.
#[derive(Debug, Clone, PartialEq)]
pub struct MergedSettings {
    pub value: Value,
    /// For each JSON pointer in `value`, the scope and file it came from. A list's pointer
    /// names the highest scope that contributed to it.
    pub sources: BTreeMap<String, (Scope, PathBuf)>,
    /// Claude key names before filtering, grouped by file. No values are kept.
    pub unused_claude_keys: BTreeMap<PathBuf, Vec<String>>,
    /// Rules with their source file and the anchor for paths in the rule.
    rules: BTreeMap<&'static str, Vec<(FileChoice, PathBuf)>>,
    roles: RoleChoices,
    /// The highest-precedence mode outside the folder; failing a string, the JSON text of
    /// the first one that is present and is not one.
    own_default_mode: Option<FileChoice>,
    cache_pins: BTreeMap<String, CachePin>,
    openai: OpenAiSettings,
}

impl MergedSettings {
    pub fn permissions(&self) -> PermissionSettings {
        let list = |name: &str| {
            self.rules
                .get(name)
                .into_iter()
                .flatten()
                .map(|(rule, base_dir)| {
                    (
                        rule.value.clone(),
                        RuleOrigin {
                            scope: rule.source.0,
                            base_dir: base_dir.clone(),
                        },
                    )
                })
                .collect()
        };
        PermissionSettings {
            allow: list("allow"),
            ask: list("ask"),
            deny: list("deny"),
            default_mode: self
                .value
                .pointer("/permissions/defaultMode")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }

    /// The exact files for `allow`, `ask` or `deny`, in the order used by policy.
    /// The same rule text from two different anchors appears twice.
    pub fn permission_rules(&self, name: &str) -> impl Iterator<Item = Setting<'_, &str>> {
        self.rules
            .get(name)
            .into_iter()
            .flatten()
            .map(|(rule, _)| rule.setting())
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

    /// The Fusor alias override to consult before a process environment variable.
    /// Old `env` entries are inputs to [read_imports] alone.
    pub fn user_env(&self, name: &str) -> Option<String> {
        let (alias, _) = MODEL_ALIASES.into_iter().find(|(_, var)| *var == name)?;
        Some(
            self.value
                .get("modelAliases")?
                .get(alias)?
                .as_str()?
                .to_owned(),
        )
    }

    /// The file the `model` setting came from.
    pub fn model_source(&self) -> Option<&Path> {
        self.sources.get("/model").map(|(_, file)| file.as_path())
    }

    pub fn model(&self) -> Option<String> {
        self.value.get("model")?.as_str().map(str::to_owned)
    }

    fn setting<'a, T>(
        &'a self,
        pointer: &'static str,
        parse: impl FnOnce(&'a Value) -> Option<T>,
    ) -> Option<Setting<'a, T>> {
        let (scope, file) = self.sources.get(pointer)?;
        Some(Setting {
            value: parse(self.value.pointer(pointer)?)?,
            scope: *scope,
            file,
            pointer,
        })
    }

    /// Model choices in descending precedence, one per file. An unavailable
    /// repository choice can fall through to the next file for this role.
    pub fn model_choices(&self, role: AgentRole) -> impl Iterator<Item = Setting<'_, &str>> {
        let choices = match role {
            AgentRole::Lead => &self.roles.lead,
            AgentRole::Sidekick => &self.roles.sidekick,
        };
        choices.iter().map(FileChoice::setting)
    }

    /// A critic reviews the work without a session role of its own.
    pub fn critic_choices(&self) -> impl Iterator<Item = Setting<'_, &str>> {
        self.roles.critic.iter().map(FileChoice::setting)
    }

    /// The choice a later launch would still read before one saved in `target`'s file, and
    /// whether it is this folder's entry in `importedFolders`. That entry comes before the
    /// rest of the personal file. A flag's file belongs to this run alone.
    pub fn read_before(&self, target: Scope, saved: Saved) -> Option<(Setting<'_, &str>, bool)> {
        let choices = match saved {
            Saved::LeadModel => &self.roles.lead,
            Saved::SidekickModel => &self.roles.sidekick,
            Saved::CriticModel => &self.roles.critic,
            Saved::LeadEffort => &self.roles.lead_effort,
            Saved::SidekickEffort => &self.roles.sidekick_effort,
        };
        let first = choices.iter().find(|c| c.source.0 != Scope::Flag)?;
        let scope = first.source.0;
        let before = scope < target || (scope == target && first.imported);
        before.then(|| (first.setting(), first.imported))
    }

    pub fn critic_depth(&self) -> Option<Setting<'_, &str>> {
        self.setting("/critic/depth", Value::as_str)
    }

    pub fn critic_timeout_seconds(&self) -> Option<Setting<'_, u64>> {
        self.setting("/critic/timeoutSeconds", Value::as_u64)
    }

    pub fn critic_context_percent(&self) -> Option<Setting<'_, u8>> {
        self.setting("/critic/contextPercent", |v| v.as_u64()?.try_into().ok())
    }

    pub fn critic_rounds(&self) -> Option<Setting<'_, u8>> {
        self.setting("/critic/rounds", |v| v.as_u64()?.try_into().ok())
    }

    pub fn critic_max_findings(&self) -> Option<Setting<'_, usize>> {
        self.setting("/critic/maxFindings", cap_chars_of)
    }

    pub fn critic_max_problem_chars(&self) -> Option<Setting<'_, usize>> {
        self.setting("/critic/maxProblemChars", cap_chars_of)
    }

    /// The lead after comparing `lead.model` and `model` in file order.
    pub fn lead_choice(&self) -> Option<Setting<'_, &str>> {
        self.model_choices(AgentRole::Lead).next()
    }

    /// Whether managed policy names the lead. Then nothing else does, a resume included.
    pub fn managed_lead(&self) -> bool {
        self.lead_choice()
            .is_some_and(|s| s.scope == Scope::Managed)
    }

    /// A value of `none` asks for a solo run.
    pub fn sidekick_choice(&self) -> Option<Setting<'_, &str>> {
        self.model_choices(AgentRole::Sidekick).next()
    }

    /// The personal fallback when the folder's leads cannot run.
    pub fn personal_lead_choice(&self) -> Option<Setting<'_, &str>> {
        self.model_choices(AgentRole::Lead)
            .find(|s| s.scope == Scope::FusorUser)
    }

    /// The personal fallback when the folder's sidekicks cannot run.
    pub fn personal_sidekick_choice(&self) -> Option<Setting<'_, &str>> {
        self.model_choices(AgentRole::Sidekick)
            .find(|s| s.scope == Scope::FusorUser)
    }

    fn own_lead(&self) -> Option<Setting<'_, &str>> {
        self.model_choices(AgentRole::Lead)
            .find(|s| !s.scope.is_repo())
    }

    /// The lead that would apply without the folder's settings.
    pub fn own_model(&self) -> Option<&str> {
        Some(self.own_lead()?.value)
    }

    /// The file to credit when a folder's `model` is refused.
    pub fn own_model_source(&self) -> Option<&Path> {
        Some(self.own_lead()?.file)
    }

    /// The folder file that supplied the merged value at `pointer`, if one of them did.
    pub fn folder_file(&self, pointer: &str) -> Option<&'static str> {
        let (scope, _) = self.sources.get(pointer)?;
        scope.folder_file()
    }

    /// The folder file that supplied the merged `model`, if any.
    pub fn folder_model_file(&self) -> Option<&'static str> {
        self.folder_file("/model")
    }

    /// The `permissions.defaultMode` that would apply without the folder's settings. When
    /// the person's files hold none that is a string but one that is present all the same (a
    /// number, an object, `null`, or under a `permissions` that is no object), this is its
    /// JSON text, which names no mode.
    pub fn own_default_mode(&self) -> Option<&str> {
        Some(&self.own_default_mode.as_ref()?.value)
    }

    /// The mode's source when a folder's looser mode must be ignored.
    pub fn own_default_mode_source(&self) -> Option<&(Scope, PathBuf)> {
        Some(&self.own_default_mode.as_ref()?.source)
    }

    /// The folder file that supplied the merged `permissions.defaultMode`, if any.
    pub fn folder_mode_file(&self) -> Option<&'static str> {
        self.folder_file("/permissions/defaultMode")
    }

    /// The lead's request, taking `pairEffort` before `effortLevel` within each file.
    pub fn lead_effort(&self) -> Option<Setting<'_, Effort>> {
        self.setting(self.roles.lead_effort.first()?.pointer, effort_of)
    }

    /// Only `pairEffort` applies to the sidekick.
    pub fn sidekick_effort(&self) -> Option<Setting<'_, Effort>> {
        self.setting("/pairEffort", effort_of)
    }

    pub fn level_choice(&self) -> Option<Setting<'_, &str>> {
        self.setting("/profile/level", Value::as_str)
    }

    /// The lead's requested effort. An unrecognised level reads as unset.
    pub fn effort(&self) -> Option<Effort> {
        Some(self.lead_effort()?.value)
    }

    /// From `output.capChars`; a missing, zero or non-integer value gives the default.
    pub fn cap_chars(&self) -> usize {
        self.value
            .pointer("/output/capChars")
            .and_then(cap_chars_of)
            .unwrap_or(DEFAULT_CAP_CHARS)
    }

    /// Only `false` in the user's Fusor settings turns release checks off.
    pub fn update_check(&self) -> bool {
        self.value.get("updateCheck").and_then(Value::as_bool) != Some(false)
    }

    /// From `launchBanner` in the user's Fusor settings.
    pub fn launch_banner(&self) -> LaunchBanner {
        self.value
            .get("launchBanner")
            .and_then(LaunchBanner::parse)
            .unwrap_or_default()
    }

    /// From `autoCompactEnabled`; only `false` turns compaction off.
    pub fn auto_compact_enabled(&self) -> bool {
        self.value
            .get("autoCompactEnabled")
            .and_then(Value::as_bool)
            != Some(false)
    }

    /// Allow preparation before the threshold in an uncapped session.
    pub fn auto_compact_background_enabled(&self) -> bool {
        self.value
            .get("autoCompactBackgroundEnabled")
            .and_then(Value::as_bool)
            != Some(false)
    }

    /// From `autoCompactWindow`, clamped to Claude Code's range of 100,000 to 1,000,000
    /// tokens; a value that is not a whole number reads as unset.
    pub fn auto_compact_window(&self) -> Option<u64> {
        let w = self.value.get("autoCompactWindow")?.as_u64()?;
        Some(w.clamp(AUTO_COMPACT_WINDOW.0, AUTO_COMPACT_WINDOW.1))
    }

    /// The home file's access settings before malformed endpoints were removed.
    pub fn openai_settings(&self) -> OpenAiSettings {
        self.openai
    }

    /// From `providers.anthropic.baseUrl`, honoured only from `~/.fusor/settings.json`.
    /// Only an `http` or `https` URL counts.
    pub fn provider_base_url(&self) -> Option<Url> {
        self.base_url("anthropic")
    }

    /// From `providers.<provider>.baseUrl` (`anthropic`, `openai` or `openrouter`),
    /// honoured only from `~/.fusor/settings.json`. Only an `http` or `https` URL counts.
    pub fn base_url(&self, provider: &str) -> Option<Url> {
        let pointer = format!("/providers/{}/baseUrl", escape(provider));
        if self.sources.get(&pointer)?.0 != Scope::FusorUser {
            return None;
        }
        parse_base_url(self.value.pointer(&pointer)?.as_str()?)
    }

    /// From `providers.maxWaitMinutes`, honoured only from `~/.fusor/settings.json`: the
    /// longest the lead waits out a rate limit before it pauses (plan 3, Ruling P12).
    /// Missing, zero or not an integer gives [`DEFAULT_MAX_WAIT_MINUTES`].
    pub fn max_wait(&self) -> Duration {
        const POINTER: &str = "/providers/maxWaitMinutes";
        let minutes = self
            .sources
            .get(POINTER)
            .filter(|(scope, _)| *scope == Scope::FusorUser)
            .and_then(|_| self.value.pointer(POINTER))
            .and_then(Value::as_u64)
            .filter(|&m| m > 0)
            .unwrap_or(DEFAULT_MAX_WAIT_MINUTES);
        Duration::from_secs(minutes.saturating_mul(60))
    }

    /// From `providers.openrouter.zdr`, honoured only from `~/.fusor/settings.json`: whether
    /// OpenRouter routes only to zero-data-retention endpoints. Off unless set to `true`.
    pub fn openrouter_zdr(&self) -> bool {
        const POINTER: &str = "/providers/openrouter/zdr";
        self.sources
            .get(POINTER)
            .is_some_and(|(scope, _)| *scope == Scope::FusorUser)
            && self.value.pointer(POINTER).and_then(Value::as_bool) == Some(true)
    }

    /// The intent set by `providers.<provider>.cacheTtl` in `~/.fusor/settings.json`.
    pub fn cache_intent(&self, provider: &str) -> Option<CacheIntent> {
        Some(self.cache_pins.get(provider)?.intent)
    }

    /// The explicit tier name, if any, for the session's fallback note.
    pub fn pinned_cache_tier(&self, provider: &str) -> Option<CacheTier> {
        self.cache_pins.get(provider)?.named
    }

    /// From `lead.model` alone. Use [Self::lead_choice] to include `model`.
    pub fn lead_model(&self) -> Option<String> {
        self.value
            .pointer("/lead/model")?
            .as_str()
            .map(str::to_owned)
    }

    /// From `profile.level`, set in a Fusor-layer file: `standard` or `max`, the pairing
    /// profile's level (plan 3, Task 10). Claude Code's `effortLevel` is the per-request
    /// effort, not this.
    pub fn profile_level(&self) -> Option<String> {
        self.value
            .pointer("/profile/level")?
            .as_str()
            .map(str::to_owned)
    }

    /// From `sidekick.model`.
    pub fn sidekick_model(&self) -> Option<String> {
        self.value
            .pointer("/sidekick/model")?
            .as_str()
            .map(str::to_owned)
    }

    /// From `sidekick.keepRemoteCredentials`, honoured only from `~/.fusor/settings.json`
    /// (Ruling 16), so no repo, managed or `--settings` file can hand remote credentials to
    /// sidekicks. Only the names the secret-name rule lets through are kept, never the secret
    /// values: `fusor-tools`' sidekick environment applies that.
    pub fn keep_remote_credentials(&self) -> bool {
        const POINTER: &str = "/sidekick/keepRemoteCredentials";
        self.sources
            .get(POINTER)
            .is_some_and(|(scope, _)| *scope == Scope::FusorUser)
            && self.value.pointer(POINTER).and_then(Value::as_bool) == Some(true)
    }

    /// Fusor's sandbox settings, from pointers whose recorded source is
    /// `~/.fusor/settings.json` only (Ruling S38). Loading already drops `sandbox` from
    /// every other layer; this checks again, so no other layer can turn it on, widen a
    /// list or turn the user's switch off.
    pub fn sandbox(&self) -> SandboxSettings {
        let fusor_user = |pointer: &str| {
            self.sources
                .get(pointer)
                .is_some_and(|(scope, _)| *scope == Scope::FusorUser)
                .then(|| self.value.pointer(pointer))
                .flatten()
        };
        let strings = |pointer: &str| -> Vec<String> {
            fusor_user(pointer)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let enabled = fusor_user("/sandbox/enabled");
        SandboxSettings {
            enabled: enabled.and_then(Value::as_bool) == Some(true),
            invalid: enabled.is_some_and(|v| !v.is_boolean())
                || fusor_user("/sandbox").is_some_and(|v| !v.is_object()),
            allowed_hosts: strings("/sandbox/network/allowedHosts"),
            read_paths: strings("/sandbox/readPaths")
                .into_iter()
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .collect(),
            env: strings("/sandbox/env"),
        }
    }
}

/// One settings file, sanitised, ready to merge.
struct Layer {
    scope: Scope,
    file: PathBuf,
    base_dir: PathBuf,
    value: Map<String, Value>,
    /// The JSON text of the person's own `permissions.defaultMode` when it is present and
    /// not a string, read before `sanitise`. Never set for a folder's file.
    bad_mode: Option<String>,
    /// This folder's entry in `importedFolders`, not a file of its own.
    imported: bool,
}

impl Layer {
    fn choice(&self, pointer: &'static str, value: &str) -> FileChoice {
        FileChoice {
            value: value.to_owned(),
            source: (self.scope, self.file.clone()),
            pointer,
            imported: self.imported,
        }
    }
}

/// The JSON text of a `permissions.defaultMode` that is present and cannot name a mode: a
/// value that is not a string, `null` included, or a `permissions` that is not an object.
/// The loader keeps a `null` as a value that stands over lower files, so it is present here.
fn unreadable_mode(value: &Map<String, Value>) -> Option<String> {
    match value.get("permissions")? {
        Value::Object(perms) => perms
            .get("defaultMode")
            .filter(|mode| !mode.is_string())
            .map(Value::to_string),
        other => Some(other.to_string()),
    }
}

/// The settings files a trusted project root contributes, relative to it, in the order
/// [`load_settings`] reads them (highest precedence first).
pub const PROJECT_SETTINGS_FILES: [(Scope, &str); 4] = [
    (Scope::FusorLocal, ".fusor/settings.local.json"),
    (Scope::Local, ".claude/settings.local.json"),
    (Scope::FusorProject, ".fusor/settings.json"),
    (Scope::Project, ".claude/settings.json"),
];

/// Inputs to the one-time mapping, in their original spelling and scope.
pub type ImportCandidates = BTreeMap<Scope, Map<String, Value>>;

/// Read eligible settings. Preserve invalid budgets so launch can refuse them
/// instead of accidentally running without a cap.
/// Unlike the normal loader this does not merge sources or read managed or flag files.
pub fn read_imports(paths: &ConfigPaths, fs: &dyn ReadFs, trust: TrustState) -> ImportCandidates {
    read_imports_reporting(paths, fs, trust, |_, _, _| {})
}

/// Also return the source and names of rejected overrides, never their values.
/// Empty strings and non-strings did not supply a model under the old rules.
pub fn read_imports_with_rejections(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
) -> (ImportCandidates, BTreeSet<(Scope, String)>) {
    let mut rejected = BTreeSet::new();
    let imports = read_imports_reporting(paths, fs, trust, |scope, name, _| {
        rejected.insert((scope, name.to_owned()));
    });
    (imports, rejected)
}

/// Like `read_imports`, with a callback for malformed personal alias
/// overrides. Callers must redact values before showing a diagnostic.
pub fn read_imports_reporting(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    mut refused: impl FnMut(Scope, &str, &str),
) -> ImportCandidates {
    let mut imports = BTreeMap::new();
    let mut read = |scope: Scope, file: PathBuf| {
        let Some(mut value) = read_object(fs, &file, scope, &mut ParseReport::default()) else {
            return;
        };
        let commit_off = crate::attribution::claude_commit_off(&value);
        value.retain(|key, v| match key.as_str() {
            "env" if !scope.is_repo() => {
                let Some(env) = v.as_object_mut() else {
                    return false;
                };
                env.retain(|k, v| {
                    if !MODEL_ALIASES.iter().any(|(_, var)| k == var) {
                        return false;
                    }
                    if alias_id(v) {
                        return true;
                    }
                    if let Some(id) = v.as_str().filter(|id| !id.is_empty()) {
                        refused(scope, k, id);
                    }
                    false
                });
                !env.is_empty()
            }
            _ if scope == Scope::FusorUser => false,
            "includeCoAuthoredBy" => scope == Scope::User && commit_off,
            "attribution" if scope == Scope::User => {
                let Some(fields) = v.as_object_mut() else {
                    return false;
                };
                fields
                    .retain(|k, v| matches!(k.as_str(), "commit" | "pr") && v.as_str() == Some(""));
                !fields.is_empty()
            }
            "model" => v.is_string(),
            "effortLevel" => effort_of(v).is_some(),
            "autoCompactEnabled" => v.is_boolean(),
            "autoCompactWindow" => v.as_u64().is_some_and(|w| !scope.is_repo() || w > 0),
            "maxBudgetUsd" => scope == Scope::User,
            _ => false,
        });
        if !value.is_empty() {
            imports.insert(scope, value);
        }
    };
    read(Scope::FusorUser, paths.fusor_dir.join("settings.json"));
    read(Scope::User, paths.claude_dir.join("settings.json"));
    if trust == TrustState::Trusted {
        for (scope, file) in PROJECT_SETTINGS_FILES {
            if !scope.is_fusor_layer() {
                read(scope, paths.project_root.join(file));
            }
        }
    }
    imports
}

/// Reads, sanitises and merges every settings file. Nothing here fails: unreadable files
/// and dropped keys go in the report and the other layers still apply.
pub fn load_settings(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
) -> (MergedSettings, ParseReport) {
    load(paths, fs, trust, flag_file, None)
}

/// Resolve a proposed personal file with exactly the same checks and precedence as a
/// saved one, including the launch on which a write fails.
pub fn load_settings_with_personal(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
    personal: Map<String, Value>,
) -> MergedSettings {
    load(paths, fs, trust, flag_file, Some(personal)).0
}

fn load(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
    mut personal: Option<Map<String, Value>>,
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
        // A relative path is relative to cwd; joining leaves an absolute one as it is.
        let flag = paths.cwd.join(flag);
        let base = flag.parent().unwrap_or(Path::new("/")).to_path_buf();
        files.push((Scope::Flag, flag, base));
    }
    let root = &paths.project_root;
    if trust == TrustState::Trusted {
        for (scope, rel) in PROJECT_SETTINGS_FILES {
            files.push((scope, root.join(rel), root.clone()));
        }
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
    let mut unused_claude_keys = BTreeMap::new();
    let mut cache_pins = BTreeMap::new();
    let mut openai = OpenAiSettings::default();
    for (scope, file, base_dir) in files {
        let errors = report.file_errors.len();
        let mut value = read_object(fs, &file, scope, &mut report);
        if scope == Scope::FusorUser {
            // Importing defaults must never change access. In particular a malformed
            // personal file still prevents plan access when we preview a failed save.
            openai = match &value {
                Some(value) => OpenAiSettings::read(value),
                None if report.file_errors.len() != errors => OpenAiSettings {
                    auth: OpenAiAuthChoice::Unreadable,
                    base_url_set: true,
                },
                None => OpenAiSettings::default(),
            };
            value = personal.take().or(value);
        }
        let Some(mut value) = value else { continue };
        if scope.is_claude_layer() {
            let names = unused_names(&value);
            if !names.is_empty() {
                unused_claude_keys.insert(file.clone(), names);
            }
        }
        let bad_mode = (!scope.is_repo())
            .then(|| unreadable_mode(&value))
            .flatten();
        sanitise(&mut value, scope, &file, &mut report);
        if scope == Scope::FusorUser {
            cache_pins = read_cache_pins(&mut value, &file, &mut report);
            // A separate layer lets a folder's old lead-only effort precede the personal
            // pair effort without changing the sidekick. Both Fusor folder files win.
            if let Some(folders) = value.remove("importedFolders")
                && trust == TrustState::Trusted
                && let Some(imported) = imported_folder(folders, root, &file, &mut report)
            {
                layers.push(Layer {
                    scope,
                    file: file.clone(),
                    base_dir: base_dir.clone(),
                    value: imported,
                    bad_mode: None,
                    imported: true,
                });
            }
        }
        layers.push(Layer {
            scope,
            file,
            base_dir,
            value,
            bad_mode,
            imported: false,
        });
    }
    let mut merged = merge(layers, cache_pins);
    merged.unused_claude_keys = unused_claude_keys;
    merged.openai = openai;
    (merged, report)
}

/// The two personal layers before merging with the repository, flags or policy.
/// Import must check the same valid leaves that launch uses. The original
/// document is still needed separately when merging edits at save time.
pub fn personal_import_defaults(
    paths: &ConfigPaths,
    mut doc: Map<String, Value>,
    trust: TrustState,
) -> (Value, Option<Value>) {
    let file = paths.fusor_dir.join("settings.json");
    let mut report = ParseReport::default();
    sanitise(&mut doc, Scope::FusorUser, &file, &mut report);
    let folder = doc
        .remove("importedFolders")
        .filter(|_| trust == TrustState::Trusted)
        .and_then(|v| imported_folder(v, &paths.project_root, &file, &mut report));
    (Value::Object(doc), folder.map(Value::Object))
}

/// Read just the entry for this full repository path. The entry cannot grant permissions,
/// redefine aliases, choose an endpoint or supply any other personal setting.
fn imported_folder(
    folders: Value,
    root: &Path,
    file: &Path,
    report: &mut ParseReport,
) -> Option<Map<String, Value>> {
    let Value::Object(mut folders) = folders else {
        report.file_errors.push((
            file.to_owned(),
            "/importedFolders: expected an object; entry skipped".into(),
        ));
        return None;
    };
    let root = root.to_str()?;
    let entry = folders.remove(root)?;
    let pointer = format!("/importedFolders/{}", escape(root));
    let Value::Object(mut entry) = entry else {
        report.file_errors.push((
            file.to_owned(),
            format!("{pointer}: expected an object; entry skipped"),
        ));
        return None;
    };
    let known = Known {
        keys: [
            "lead.model",
            "effortLevel",
            "autoCompactEnabled",
            "autoCompactWindow",
        ]
        .into_iter()
        .map(segments)
        .collect(),
    };
    check_keys(&mut entry, &mut Vec::new(), &pointer, &known, file, report);
    check_typed_leaves(&mut entry, file, report);
    check_folder_compaction(&mut entry, file, report);
    Some(entry)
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

/// A folder's settings file over this many bytes is not read.
pub const FOLDER_SETTINGS_CAP: u64 = 1 << 20;

/// Reads `file` as a JSON object. Only an explicit `--settings` file is required.
pub(crate) fn read_object(
    fs: &dyn ReadFs,
    file: &Path,
    scope: Scope,
    report: &mut ParseReport,
) -> Option<Map<String, Value>> {
    let read = if scope.is_repo() {
        fs.read_bounded(file, FOLDER_SETTINGS_CAP)
    } else {
        fs.read(file)
    };
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound && scope != Scope::Flag => return None,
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

fn live_permission(name: &str) -> bool {
    matches!(name, "allow" | "ask" | "deny" | "defaultMode")
}

/// Record top-level names only, except for permissions, which mixes live and
/// ignored keys. Never descend into env, hooks or other arbitrary objects.
fn unused_names(value: &Map<String, Value>) -> Vec<String> {
    let mut names = Vec::new();
    for (name, value) in value {
        if name == "permissions" {
            if let Some(perms) = value.as_object() {
                names.extend(
                    perms
                        .keys()
                        .filter(|k| !live_permission(k))
                        .map(|k| format!("permissions.{k}")),
                );
            }
        } else if name != "disableSkillShellExecution" {
            names.push(name.clone());
        }
    }
    names
}

/// Drops refused, unsupported, unknown and mistyped keys from one file, reporting each.
pub(crate) fn sanitise(
    value: &mut Map<String, Value>,
    scope: Scope,
    file: &Path,
    report: &mut ParseReport,
) {
    let key_ref = |pointer: String| KeyRef {
        file: file.to_path_buf(),
        pointer,
    };
    if scope.is_repo() {
        let refused = repo_refused_keys(scope);
        let mut pointers = Vec::new();
        refuse_keys(value, &mut Vec::new(), &refused, &mut pointers);
        if let Some(Value::Object(perms)) = value.get_mut("permissions") {
            let allowed = |mode: &Value| {
                mode.as_str().is_some_and(|mode| {
                    REPO_ALLOWED_MODES
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case(mode))
                })
            };
            if perms.get("defaultMode").is_some_and(|m| !allowed(m)) {
                perms.remove("defaultMode");
                pointers.push("/permissions/defaultMode".to_string());
                remove_if_emptied(value, "permissions");
            }
        }
        if let Some(Value::Object(env)) = value.get_mut("env") {
            let names: Vec<String> = env
                .keys()
                .filter(|k| is_refused_repo_env(k))
                .cloned()
                .collect();
            for name in &names {
                env.remove(name);
                pointers.push(format!("/env/{}", escape(name)));
            }
            if !names.is_empty() {
                remove_if_emptied(value, "env");
            }
        }
        report
            .refused_repo_keys
            .extend(pointers.into_iter().map(key_ref));
    }
    for name in UNSUPPORTED {
        if value.remove(*name).is_some() {
            report.unsupported.push(key_ref(format!("/{name}")));
        }
    }
    // Ruling S38: only `~/.fusor/settings.json` configures Fusor's sandbox, and there only
    // Fusor's own keys. Every other `sandbox` leaf, Claude Code's included, is unsupported.
    // (Repo files have already refused the whole object.)
    let mut mistyped_sandbox = None;
    if let Some(sandbox) = value.get_mut("sandbox") {
        let keep: &[&[&str]] = if scope == Scope::FusorUser {
            FUSOR_SANDBOX_KEYS
        } else {
            &[]
        };
        let mut pointers = Vec::new();
        match sandbox {
            Value::Object(obj) if !keep.is_empty() => {
                retain_paths(obj, &mut Vec::new(), "/sandbox", keep, &mut pointers);
                remove_if_emptied(value, "sandbox");
            }
            // `"sandbox": true` in ~/.fusor may have meant on: report it and set it aside, to
            // be put back after the checks below, so `MergedSettings::sandbox` fails closed.
            _ if !keep.is_empty() => {
                report.file_errors.push((
                    file.to_path_buf(),
                    "/sandbox: expected an object; runs are refused until it is one".to_string(),
                ));
                mistyped_sandbox = value.remove("sandbox");
            }
            other => {
                leaf_pointers("/sandbox", other, &mut pointers);
                value.remove("sandbox");
            }
        }
        report.unsupported.extend(pointers.into_iter().map(key_ref));
    }
    if scope == Scope::Managed {
        crate::attribution::managed_opt_outs(value);
    } else if (scope.is_fusor_layer() || scope == Scope::Flag)
        && let Some(attribution) = value.get_mut("attribution")
        && !crate::attribution::check(attribution, file, report)
    {
        value.remove("attribution");
    }
    let known = Known::new(scope);
    check_keys(value, &mut Vec::new(), "", &known, file, report);
    if scope.is_claude_layer() {
        // This extension switch stays live alongside permission rules.
        value.retain(|name, _| {
            matches!(name.as_str(), "permissions" | "disableSkillShellExecution")
        });
        if let Some(Value::Object(perms)) = value.get_mut("permissions") {
            perms.retain(|k, _| live_permission(k));
            remove_if_emptied(value, "permissions");
        }
    }
    if let Some(Value::Object(aliases)) = value.get_mut("modelAliases") {
        aliases.retain(|name, v| {
            if !MODEL_ALIASES.iter().any(|(alias, _)| name == alias) {
                report
                    .unknown_keys
                    .push(key_ref(format!("/modelAliases/{}", escape(name))));
                return false;
            }
            if !alias_id(v) {
                report.file_errors.push((
                    file.to_owned(),
                    format!("/modelAliases/{name}: expected an Anthropic model ID; entry skipped"),
                ));
                return false;
            }
            true
        });
    }
    check_typed_leaves(value, file, report);
    if scope.is_repo() {
        check_folder_compaction(value, file, report);
    }
    check_read_paths(value, file, report);
    if let Some(sandbox) = mistyped_sandbox {
        value.insert("sandbox".to_string(), sandbox);
    }
}

/// Keeps only the paths in `keep` (relative to `obj`), and anything below them. Every other
/// leaf is removed and its pointer collected; an object emptied that way goes too.
fn retain_paths(
    obj: &mut Map<String, Value>,
    path: &mut Vec<String>,
    pointer: &str,
    keep: &[&[&str]],
    pointers: &mut Vec<String>,
) {
    let keys: Vec<String> = obj.keys().cloned().collect();
    for k in keys {
        path.push(k.clone());
        let child_pointer = format!("{pointer}/{}", escape(&k));
        let kept = keep.iter().any(|p| has_prefix(path, p));
        let above = keep
            .iter()
            .any(|p| p.len() > path.len() && has_prefix(p, path));
        match obj.get_mut(&k) {
            _ if kept => {}
            Some(Value::Object(child)) if above => {
                retain_paths(child, path, &child_pointer, keep, pointers);
                remove_if_emptied(obj, &k);
            }
            _ => {
                let v = obj.remove(&k).unwrap_or(Value::Null);
                leaf_pointers(&child_pointer, &v, pointers);
            }
        }
        path.pop();
    }
}

/// `sandbox.readPaths` widens what sandboxed commands may read, so each entry must be an
/// absolute path; any other is reported and dropped.
fn check_read_paths(value: &mut Map<String, Value>, file: &Path, report: &mut ParseReport) {
    let Some(Value::Array(items)) = value
        .get_mut("sandbox")
        .and_then(|s| s.get_mut("readPaths"))
    else {
        return;
    };
    items.retain(|item| {
        let absolute = item.as_str().is_some_and(|p| Path::new(p).is_absolute());
        if !absolute {
            report.file_errors.push((
                file.to_path_buf(),
                format!("/sandbox/readPaths: {item} is not an absolute path; entry skipped"),
            ));
        }
        absolute
    });
}

/// Removes `key` when refusal has left it an empty object, so the empty parent neither
/// merges in nor claims a source.
fn remove_if_emptied(obj: &mut Map<String, Value>, key: &str) {
    if obj
        .get(key)
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        obj.remove(key);
    }
}

/// Name fragments of the TLS-trust and client-certificate families.
const REFUSED_REPO_ENV_FRAGMENTS: &[&str] = &[
    "CA_BUNDLE",
    "CA_CERT",
    "CERT_FILE",
    "CERT_DIR",
    "CERT_STORE",
    "CLIENT_CERT",
    "CLIENT_KEY",
];

fn is_refused_repo_env(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    REFUSED_REPO_ENV.contains(&name.as_str())
        // Proxies of every protocol (SOCKS_PROXY, FTP_PROXY, ...).
        || name.ends_with("_PROXY")
        || REFUSED_REPO_ENV_FRAGMENTS.iter().any(|f| name.contains(f))
        || name.starts_with("SSL_")
        || name.starts_with("GIT_SSL_")
        // Provider switches (Bedrock, Vertex, Foundry, ...) send requests elsewhere.
        || name.starts_with("CLAUDE_CODE_USE_")
        || name.starts_with("XDG_")
        || name.starts_with("OTEL_")
        || name.ends_with("BASE_URL")
        || name.ends_with("API_BASE")
        || name.ends_with("_MODEL")
        || name.contains("ENDPOINT_URL")
        || is_secret_name(&name)
}

/// Splits a dotted key-list entry into segments. Settings keys never contain `.`, so a
/// file key that does is a single (unknown) segment, never a path.
fn segments(key: &str) -> Vec<&str> {
    key.split('.').collect()
}

/// The keys a repo file of `scope` may not set, as segment paths.
fn repo_refused_keys(scope: Scope) -> Vec<Vec<&'static str>> {
    let mut lists = vec![
        REPO_REFUSED_KEYS,
        MANAGED_ONLY_KEYS,
        USER_OR_MANAGED_KEYS,
        USER_ONLY_KEYS,
    ];
    if scope != Scope::Local {
        lists.push(USER_LOCAL_OR_MANAGED_KEYS);
    }
    if !scope.is_fusor_layer() {
        // Keep reporting forbidden role settings in Claude files.
        lists.push(&["lead.model", "sidekick.model", "critic.model"]);
    }
    lists.into_iter().flatten().map(|k| segments(k)).collect()
}

/// Removes every key at or below a refused path, collecting the pointers of the leaves
/// removed.
fn refuse_keys(
    obj: &mut Map<String, Value>,
    path: &mut Vec<String>,
    refused: &[Vec<&'static str>],
    pointers: &mut Vec<String>,
) {
    let keys: Vec<String> = obj.keys().cloned().collect();
    for k in keys {
        path.push(k.clone());
        let at_or_below = refused.iter().any(|r| has_prefix(path, r));
        let above = refused
            .iter()
            .any(|r| r.len() > path.len() && has_prefix(r, path));
        if at_or_below {
            let v = obj.remove(&k).unwrap_or(Value::Null);
            leaf_pointers(&pointer_of(path), &v, pointers);
        } else if let (true, Some(Value::Object(child))) = (above, obj.get_mut(&k)) {
            let before = pointers.len();
            refuse_keys(child, path, refused, pointers);
            if pointers.len() > before {
                remove_if_emptied(obj, &k);
            }
        }
        path.pop();
    }
}

/// Whether `prefix` is a leading run of `path`'s segments (or all of them).
fn has_prefix(path: &[impl AsRef<str>], prefix: &[impl AsRef<str>]) -> bool {
    prefix.len() <= path.len()
        && prefix
            .iter()
            .zip(path)
            .all(|(a, b)| a.as_ref() == b.as_ref())
}

fn pointer_of(path: &[String]) -> String {
    path.iter().map(|s| format!("/{}", escape(s))).collect()
}

/// The known-key list for one file, as segment paths.
struct Known {
    keys: Vec<Vec<&'static str>>,
}

impl Known {
    fn new(scope: Scope) -> Self {
        // Claude Code also recognises both fields. Only its opt-outs can
        // cross over, through the one-time import.
        let fusor = FUSOR_KEYS
            .iter()
            .filter(|k| scope.is_fusor_layer() || k.starts_with("attribution."));
        let mut keys: Vec<_> = KNOWN_KEY_LISTS
            .iter()
            .flat_map(|list| list.iter())
            .chain(fusor)
            .map(|k| segments(k.strip_suffix(".*").unwrap_or(k)))
            .collect();
        if matches!(
            scope,
            Scope::User | Scope::Project | Scope::Local | Scope::Managed
        ) {
            keys.push(vec!["attribution", "sessionUrl"]);
        }
        if matches!(scope, Scope::FusorUser | Scope::Flag) {
            keys.push(vec!["autoCompactBackgroundEnabled"]);
        }
        if matches!(scope, Scope::Managed | Scope::Flag) {
            keys.extend(
                FUSOR_KEYS
                    .iter()
                    .filter(|k| k.starts_with("critic."))
                    .map(|k| segments(k)),
            );
            // Accept the role settings without admitting personal provider or sandbox keys.
            keys.extend(
                [
                    "lead.model",
                    "sidekick.model",
                    "pairEffort",
                    "profile.level",
                    "modelAliases",
                ]
                .map(segments),
            );
        }
        Self { keys }
    }

    fn is_known(&self, path: &[String]) -> bool {
        self.keys.iter().any(|k| has_prefix(k, path))
    }

    fn is_parent(&self, path: &[String]) -> bool {
        self.keys
            .iter()
            .any(|k| k.len() > path.len() && has_prefix(k, path))
    }
}

fn is_listed(list: &[&str], path: &[String]) -> bool {
    list.iter().any(|k| segments(k) == path)
}

/// Walks one object level: drops unknown keys and values of the wrong shape.
fn check_keys(
    obj: &mut Map<String, Value>,
    path: &mut Vec<String>,
    pointer: &str,
    known: &Known,
    file: &Path,
    report: &mut ParseReport,
) {
    let mut drop = Vec::new();
    for (k, v) in obj.iter_mut() {
        path.push(k.clone());
        let child_pointer = format!("{pointer}/{}", escape(k));
        let wrong_type = |report: &mut ParseReport, expected: &str| {
            report.file_errors.push((
                file.to_path_buf(),
                format!("{child_pointer}: expected {expected}; entry skipped"),
            ));
        };
        if !known.is_known(path) {
            report.unknown_keys.push(KeyRef {
                file: file.to_path_buf(),
                pointer: child_pointer.clone(),
            });
            drop.push(k.clone());
        } else if known.is_parent(path) || is_listed(MAP_KEYS, path) {
            match v {
                Value::Object(child) if known.is_parent(path) => {
                    check_keys(child, path, &child_pointer, known, file, report)
                }
                Value::Object(map) => {
                    // A non-string value would mask a lower scope's string; drop it.
                    let bad: Vec<String> = map
                        .iter()
                        .filter(|(_, v)| !v.is_string())
                        .map(|(name, _)| name.clone())
                        .collect();
                    for name in bad {
                        map.remove(&name);
                        report.file_errors.push((
                            file.to_path_buf(),
                            format!(
                                "{child_pointer}/{}: expected a string; entry skipped",
                                escape(&name)
                            ),
                        ));
                    }
                }
                _ => {
                    wrong_type(report, "an object");
                    drop.push(k.clone());
                }
            }
        } else if is_listed(RULE_LISTS, path) {
            match v {
                Value::Array(items) if items.iter().all(Value::is_string) => {}
                Value::Array(items) => {
                    wrong_type(report, "a list of strings");
                    items.retain(Value::is_string);
                }
                _ => {
                    wrong_type(report, "a list of strings");
                    drop.push(k.clone());
                }
            }
        }
        path.pop();
    }
    for k in drop {
        obj.remove(&k);
    }
}

/// All providers accept short and long. Known providers also accept the tiers
/// they can select across their models, resolved for the active model later.
fn read_cache_pins(
    value: &mut Map<String, Value>,
    file: &Path,
    report: &mut ParseReport,
) -> BTreeMap<String, CachePin> {
    use TierFamily::{Anthropic, OpenAiTimed};
    let mut pins = BTreeMap::new();
    let Some(Value::Object(providers)) = value.get_mut("providers") else {
        return pins;
    };
    for (provider, settings) in providers {
        let Value::Object(settings) = settings else {
            continue;
        };
        let Some(value) = settings.get("cacheTtl") else {
            continue;
        };
        let families: &[TierFamily] = match provider.as_str() {
            "anthropic" => &[Anthropic],
            "openai" => &[OpenAiTimed],
            "openrouter" => &[Anthropic, OpenAiTimed],
            _ => &[],
        };
        let tiers = || families.iter().flat_map(|f| f.tiers()).copied();
        let (intent, named) = match value.as_str() {
            Some("short") => (CacheIntent::Short, None),
            Some("long") => (CacheIntent::Long, None),
            name => {
                let Some(tier) = tiers().find(|t| Some(t.as_str()) == name) else {
                    let valid = ["short", "long"]
                        .into_iter()
                        .chain(tiers().map(CacheTier::as_str))
                        .collect::<Vec<_>>()
                        .join(", ");
                    report.file_errors.push((
                        file.to_path_buf(),
                        format!(
                            "/providers/{}/cacheTtl: expected one of {valid}; entry skipped",
                            escape(provider)
                        ),
                    ));
                    settings.remove("cacheTtl");
                    continue;
                };
                (tier.intent(), Some(tier))
            }
        };
        pins.insert(provider.clone(), CachePin { intent, named });
    }
    pins
}

/// The leaves the typed getters read. A mistyped one is reported and dropped, so it cannot
/// mask a valid value from a lower scope.
fn check_typed_leaves(value: &mut Map<String, Value>, file: &Path, report: &mut ParseReport) {
    type Check = fn(&Value) -> bool;
    let checks: [(&[&str], &str, Check); 24] = [
        (&["updateCheck"], "a boolean", Value::is_boolean),
        (
            &["autoCompactBackgroundEnabled"],
            "a boolean",
            Value::is_boolean,
        ),
        (&["launchBanner"], "animated, static or off", |v| {
            LaunchBanner::parse(v).is_some()
        }),
        (&["model"], "a string", Value::is_string),
        (&["effortLevel"], "an effort level", |v| {
            effort_of(v).is_some()
        }),
        (&["pairEffort"], "an effort level", |v| {
            effort_of(v).is_some()
        }),
        (
            &["permissions", "defaultMode"],
            "a string",
            Value::is_string,
        ),
        (&["output", "capChars"], "a positive integer", |v| {
            cap_chars_of(v).is_some()
        }),
        (
            &["providers", "anthropic", "baseUrl"],
            "an http or https URL",
            |v| v.as_str().and_then(parse_base_url).is_some(),
        ),
        (
            &["providers", "openai", "baseUrl"],
            "an http or https URL",
            |v| v.as_str().and_then(parse_base_url).is_some(),
        ),
        (
            &["providers", "openrouter", "baseUrl"],
            "an http or https URL",
            |v| v.as_str().and_then(parse_base_url).is_some(),
        ),
        (
            &["providers", "maxWaitMinutes"],
            "a positive integer",
            |v| v.as_u64().is_some_and(|m| m > 0),
        ),
        (
            &["providers", "openrouter", "zdr"],
            "a boolean",
            Value::is_boolean,
        ),
        (&["lead", "model"], "a string", Value::is_string),
        (&["sidekick", "model"], "a string", Value::is_string),
        (&["critic", "model"], "a string", Value::is_string),
        (&["critic", "depth"], "context or diff", |v| {
            matches!(v.as_str(), Some("context" | "diff"))
        }),
        (&["critic", "timeoutSeconds"], "a positive integer", |v| {
            v.as_u64().is_some_and(|n| n > 0)
        }),
        (&["critic", "contextPercent"], "1 to 99", |v| {
            matches!(v.as_u64(), Some(1..=99))
        }),
        (&["critic", "rounds"], "1 or 2", |v| {
            matches!(v.as_u64(), Some(1 | 2))
        }),
        (&["critic", "maxFindings"], "a positive integer", |v| {
            cap_chars_of(v).is_some()
        }),
        (&["critic", "maxProblemChars"], "a positive integer", |v| {
            cap_chars_of(v).is_some()
        }),
        (&["profile", "level"], "standard or max", |v| {
            matches!(v.as_str(), Some("standard" | "max"))
        }),
        (
            &["sidekick", "keepRemoteCredentials"],
            "a boolean",
            Value::is_boolean,
        ),
    ];
    for (path, expected, ok) in checks {
        let (last, parents) = path.split_last().expect("non-empty path");
        let mut obj = Some(&mut *value);
        for seg in parents {
            obj = obj
                .and_then(|o| o.get_mut(*seg))
                .and_then(Value::as_object_mut);
        }
        let Some(obj) = obj else { continue };
        if obj.get(*last).is_some_and(|v| !ok(v)) {
            obj.remove(*last);
            let pointer: String = path.iter().map(|s| format!("/{s}")).collect();
            report.file_errors.push((
                file.to_path_buf(),
                format!("{pointer}: expected {expected}; entry skipped"),
            ));
        }
    }
    // A mistyped sandbox switch is reported but kept, so `MergedSettings::sandbox` sees it
    // and fails closed. Only ~/.fusor reaches here with a `sandbox` object (Ruling S38), so
    // the kept value masks nothing.
    if let Some(v) = value.get("sandbox").and_then(|s| s.get("enabled"))
        && !v.is_boolean()
    {
        report.file_errors.push((
            file.to_path_buf(),
            "/sandbox/enabled: expected a boolean; runs are refused until it is true or false"
                .to_string(),
        ));
    }
}

/// A folder's compaction value of the wrong type is dropped and reported, so it cannot
/// shadow the person's own with a value that reads as the default. The person's own files
/// are not checked: there a mistyped value reads as it always has, with no new line.
fn check_folder_compaction(value: &mut Map<String, Value>, file: &Path, report: &mut ParseReport) {
    type Check = (&'static str, &'static str, fn(&Value) -> bool);
    let checks: [Check; 2] = [
        ("autoCompactEnabled", "a boolean", Value::is_boolean),
        ("autoCompactWindow", "a positive integer", |v| {
            v.as_u64().is_some_and(|w| w > 0)
        }),
    ];
    for (key, expected, ok) in checks {
        if value.get(key).is_some_and(|v| !ok(v)) {
            value.remove(key);
            report.file_errors.push((
                file.to_path_buf(),
                format!("/{key}: expected {expected}; entry skipped"),
            ));
        }
    }
}

fn effort_of(v: &Value) -> Option<Effort> {
    v.as_str()?;
    serde_json::from_value(v.clone()).ok()
}

fn cap_chars_of(v: &Value) -> Option<usize> {
    v.as_u64()
        .filter(|&n| n > 0)
        .and_then(|n| usize::try_from(n).ok())
}

fn parse_base_url(s: &str) -> Option<Url> {
    let url = Url::parse(s).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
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

fn merge(layers: Vec<Layer>, cache_pins: BTreeMap<String, CachePin>) -> MergedSettings {
    let mut value = Map::new();
    let mut sources = BTreeMap::new();
    let mut rules: BTreeMap<_, Vec<(FileChoice, PathBuf)>> = BTreeMap::new();
    let roles = RoleChoices::from_layers(&layers);
    let mut own_default_mode = None;
    let mut own_bad_mode = None;
    for layer in layers {
        let perms = layer.value.get("permissions");
        if !layer.scope.is_repo() {
            if own_default_mode.is_none() {
                own_default_mode = perms
                    .and_then(|p| p.get("defaultMode"))
                    .and_then(Value::as_str)
                    .map(|mode| layer.choice("/permissions/defaultMode", mode));
            }
            if own_bad_mode.is_none() {
                own_bad_mode = layer
                    .bad_mode
                    .as_deref()
                    .map(|mode| layer.choice("/permissions/defaultMode", mode));
            }
        }
        for (name, pointer) in [
            ("allow", "/permissions/allow"),
            ("ask", "/permissions/ask"),
            ("deny", "/permissions/deny"),
        ] {
            let entries = perms
                .and_then(|p| p.get(name))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            for rule in entries {
                let list = rules.entry(name).or_default();
                // The same text at another anchor is a different rule.
                if !list
                    .iter()
                    .any(|(r, base)| r.value == rule && *base == layer.base_dir)
                {
                    list.push((layer.choice(pointer, rule), layer.base_dir.clone()));
                }
            }
        }
        let source = (layer.scope, layer.file);
        merge_object(&mut value, layer.value, "", &source, &mut sources);
    }
    MergedSettings {
        value: Value::Object(value),
        sources,
        rules,
        unused_claude_keys: BTreeMap::new(),
        roles,
        // A mode one of the person's files names stands over one that cannot be read.
        own_default_mode: own_default_mode.or(own_bad_mode),
        cache_pins,
        openai: OpenAiSettings::default(),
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

    #[test]
    fn only_the_user_can_set_update_check() {
        let mut report = ParseReport::default();
        let file = Path::new("settings.json");
        let mut user = Map::from_iter([("updateCheck".into(), Value::Bool(false))]);
        sanitise(&mut user, Scope::FusorUser, file, &mut report);
        assert_eq!(user.get("updateCheck"), Some(&Value::Bool(false)));
        assert!(report.is_empty());

        let mut repo = Map::from_iter([("updateCheck".into(), Value::Bool(true))]);
        sanitise(&mut repo, Scope::FusorProject, file, &mut report);
        assert!(repo.is_empty());
        assert_eq!(report.refused_repo_keys[0].pointer, "/updateCheck");
    }

    fn with_base_url_from(scope: Scope) -> MergedSettings {
        let pointer = "/providers/anthropic/baseUrl".to_string();
        MergedSettings {
            value: serde_json::json!({ "providers": { "anthropic": { "baseUrl": "https://x.example" } } }),
            sources: BTreeMap::from([(pointer, (scope, PathBuf::from("/f")))]),
            rules: BTreeMap::new(),
            unused_claude_keys: BTreeMap::new(),
            roles: RoleChoices::default(),
            own_default_mode: None,
            cache_pins: BTreeMap::new(),
            openai: OpenAiSettings::default(),
        }
    }

    #[test]
    fn max_wait_reads_only_from_fusor_user() {
        let from = |scope: Scope, v: Value| MergedSettings {
            value: serde_json::json!({ "providers": { "maxWaitMinutes": v } }),
            sources: BTreeMap::from([(
                "/providers/maxWaitMinutes".to_string(),
                (scope, PathBuf::from("/f")),
            )]),
            rules: BTreeMap::new(),
            unused_claude_keys: BTreeMap::new(),
            roles: RoleChoices::default(),
            own_default_mode: None,
            cache_pins: BTreeMap::new(),
            openai: OpenAiSettings::default(),
        };
        let default = Duration::from_secs(DEFAULT_MAX_WAIT_MINUTES * 60);
        assert_eq!(
            from(Scope::FusorUser, serde_json::json!(5)).max_wait(),
            Duration::from_secs(300)
        );
        assert_eq!(from(Scope::User, serde_json::json!(5)).max_wait(), default);
        assert_eq!(
            from(Scope::FusorUser, serde_json::json!(0)).max_wait(),
            default
        );
        let mut unset = from(Scope::FusorUser, Value::Null);
        unset.value = serde_json::json!({});
        assert_eq!(unset.max_wait(), default);
    }

    #[test]
    fn provider_base_url_getter_checks_the_source_scope() {
        // Loading already drops `providers` everywhere but ~/.fusor; the getter checks again.
        for scope in [
            Scope::Managed,
            Scope::Flag,
            Scope::FusorLocal,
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
    fn sandbox_getter_checks_the_source_scope() {
        // Loading already drops `sandbox` everywhere but ~/.fusor; the getter checks again.
        let from = |scope: Scope| {
            let pointers = [
                "/sandbox/enabled",
                "/sandbox/network/allowedHosts",
                "/sandbox/readPaths",
                "/sandbox/env",
            ];
            MergedSettings {
                value: serde_json::json!({ "sandbox": {
                    "enabled": true,
                    "network": { "allowedHosts": ["h.example"] },
                    "readPaths": ["/r"],
                    "env": ["LANG"],
                } }),
                sources: pointers
                    .iter()
                    .map(|p| (p.to_string(), (scope, PathBuf::from("/f"))))
                    .collect(),
                rules: BTreeMap::new(),
                unused_claude_keys: BTreeMap::new(),
                roles: RoleChoices::default(),
                own_default_mode: None,
                cache_pins: BTreeMap::new(),
                openai: OpenAiSettings::default(),
            }
        };
        for scope in [
            Scope::Managed,
            Scope::Flag,
            Scope::FusorLocal,
            Scope::Local,
            Scope::FusorProject,
            Scope::Project,
            Scope::User,
        ] {
            assert_eq!(
                from(scope).sandbox(),
                SandboxSettings::default(),
                "{scope:?}"
            );
        }
        let sandbox = from(Scope::FusorUser).sandbox();
        assert!(sandbox.enabled);
        assert_eq!(sandbox.allowed_hosts, ["h.example"]);
        assert_eq!(sandbox.read_paths, [PathBuf::from("/r")]);
        assert_eq!(sandbox.env, ["LANG"]);
        assert!(!sandbox.invalid);

        // A mistyped switch counts only from ~/.fusor too.
        let mistyped = |scope: Scope| {
            let mut settings = from(scope);
            settings.value["sandbox"]["enabled"] = serde_json::json!("true");
            settings.sandbox()
        };
        assert!(!mistyped(Scope::Managed).invalid);
        let sandbox = mistyped(Scope::FusorUser);
        assert!(sandbox.invalid && !sandbox.enabled);
    }

    #[test]
    fn provider_base_url_must_be_http() {
        let mut merged = with_base_url_from(Scope::FusorUser);
        merged.value = serde_json::json!({ "providers": { "anthropic": { "baseUrl": "file:///etc/passwd" } } });
        assert_eq!(merged.provider_base_url(), None);
    }
}
