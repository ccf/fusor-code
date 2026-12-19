//! Configuration loading, including parsing configs already in Claude Code format.

mod accepted;
mod fs;
mod imports;
mod instructions;
mod paths;
mod report;
mod rules;
mod settings;
mod trust;

pub use accepted::{
    Breadth, FolderRules, Rule, breadth, folder_rules, folder_settings_not_plain, new_rules,
    removed_rules,
};
#[cfg(any(test, feature = "test-util"))]
pub use fs::RecordingFs;
pub use fs::{NEVER_READ, NotBounded, OnceFs, ReadFs, StdFs};
pub use imports::{ImportCtx, MAX_IMPORT_HOPS, expand_imports};
pub use instructions::{
    InstructionFile, LoadReason, MAX_INSTRUCTION_BYTES, MAX_INSTRUCTION_CHARS, OnDemand,
    load_launch_instructions,
};
pub use paths::{ConfigPaths, TasksDirError};
pub use report::{FolderSkip, KeyRef, ParseReport};
pub use settings::{
    DEFAULT_CAP_CHARS, DEFAULT_MAX_WAIT_MINUTES, FUSOR_KEYS, LaunchBanner, MODEL_ALIASES,
    MergedSettings, OpenAiAuthChoice, OpenAiSettings, PROJECT_SETTINGS_FILES, PermissionSettings,
    RuleOrigin, SandboxSettings, Scope, Setting, TrustState, is_secret_name, load_settings,
    load_settings_with_personal, read_imports,
};
pub use trust::{
    ContentKind, RecordLimit, TrustError, TrustStore, TrustView, record_limit, too_broad,
};
