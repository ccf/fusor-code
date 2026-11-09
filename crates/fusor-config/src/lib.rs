//! Configuration loading, including parsing configs already in Claude Code format.

mod fs;
mod paths;
mod report;
mod settings;

#[cfg(any(test, feature = "test-util"))]
pub use fs::RecordingFs;
pub use fs::{NEVER_READ, ReadFs, StdFs};
pub use paths::ConfigPaths;
pub use report::{KeyRef, ParseReport};
pub use settings::{
    DEFAULT_CAP_CHARS, FUSOR_KEYS, MergedSettings, PermissionSettings, RuleOrigin, Scope,
    TrustState, load_settings,
};
