//! What a settings load skipped, refused or could not read. None of it fails the load.

use std::path::PathBuf;

/// One key in one settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRef {
    pub file: PathBuf,
    /// A JSON pointer, such as `/env/ANTHROPIC_BASE_URL`.
    pub pointer: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParseReport {
    /// Keys not in the known-key list. Each is dropped.
    pub unknown_keys: Vec<KeyRef>,
    /// Keys a repo file may not set (endpoints, keys, redirecting environment). Each is dropped.
    pub refused_repo_keys: Vec<KeyRef>,
    /// Known keys Fusor does not support yet. Each is dropped.
    pub unsupported: Vec<KeyRef>,
    /// Files that could not be read or parsed, and entries of the wrong type.
    pub file_errors: Vec<(PathBuf, String)>,
}

impl ParseReport {
    pub fn is_empty(&self) -> bool {
        self.unknown_keys.is_empty()
            && self.refused_repo_keys.is_empty()
            && self.unsupported.is_empty()
            && self.file_errors.is_empty()
    }

    pub fn merge(&mut self, other: ParseReport) {
        self.unknown_keys.extend(other.unknown_keys);
        self.refused_repo_keys.extend(other.refused_repo_keys);
        self.unsupported.extend(other.unsupported);
        self.file_errors.extend(other.file_errors);
    }
}
