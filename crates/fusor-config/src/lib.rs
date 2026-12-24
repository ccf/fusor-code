//! Configuration loading, including parsing configs already in Claude Code format.

mod accepted;
mod attribution;
mod fs;
mod imports;
mod instructions;
mod paths;
mod report;
pub mod roles;
mod rules;
mod settings;
pub mod skills;
mod trust;

pub use accepted::{
    Breadth, FolderRules, Rule, breadth, folder_rules, folder_settings_not_plain, new_rules,
    removed_rules,
};
pub use attribution::{Attribution, MAX_LINE_CHARS, MAX_TRAILERS, direction_mark};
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
    DEFAULT_CAP_CHARS, DEFAULT_MAX_WAIT_MINUTES, FOLDER_SETTINGS_CAP, FUSOR_KEYS, ImportCandidates,
    LaunchBanner, MODEL_ALIASES, MergedSettings, OpenAiAuthChoice, OpenAiSettings,
    PROJECT_SETTINGS_FILES, PermissionSettings, RuleOrigin, SandboxSettings, Saved, Scope, Setting,
    TrustState, is_secret_name, load_settings, load_settings_with_personal,
    personal_import_defaults, read_imports, read_imports_reporting, read_imports_with_rejections,
};
pub use trust::{
    ContentKind, RecordLimit, TrustError, TrustStore, TrustView, lock_settings_exclusive,
    lock_settings_shared, record_limit, too_broad,
};
