//! What a settings load skipped, refused or could not read. None of it fails the load.

use std::path::PathBuf;

/// One key in one settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRef {
    pub file: PathBuf,
    /// A JSON pointer, such as `/env/ANTHROPIC_BASE_URL`.
    pub pointer: String,
}

/// A read one of the person's own instruction files asked for (the file itself through a
/// link, or an import at any depth) that resolved inside a project whose files the session
/// does not load. It was never opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSkip {
    /// The file that asked: the instruction file as written, or the file holding the import.
    pub asked_by: PathBuf,
    /// The resolved path that was not read.
    pub path: PathBuf,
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
    /// Invalid attribution fields fall back to defaults even in an explicit `--settings` file.
    pub attribution_warnings: Vec<(PathBuf, String)>,
    /// The person's own instruction reads skipped because they resolved inside a project
    /// whose files are not loaded. A launch says each in a line of its own, so they are not
    /// in `file_errors` and [`ParseReport::is_empty`] does not count them.
    pub folder_skips: Vec<FolderSkip>,
}

impl ParseReport {
    /// Records a [`FolderSkip`] once, against the file that asked.
    pub(crate) fn skip_in_folder(&mut self, asked_by: &std::path::Path, real: PathBuf) {
        let skip = FolderSkip {
            asked_by: asked_by.to_path_buf(),
            path: real,
        };
        if self.folder_skips.contains(&skip) {
            return;
        }
        self.folder_skips.push(skip);
    }

    /// The skips as `file_errors` entries, for a report that lists everything in one place.
    pub fn folder_skips_as_errors(&self) -> Vec<(PathBuf, String)> {
        self.folder_skips
            .iter()
            .map(|skip| {
                (
                    skip.asked_by.clone(),
                    format!(
                        "asks for {}, which is inside this folder, whose files are not \
                         loaded; skipped, not read",
                        skip.path.display()
                    ),
                )
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.unknown_keys.is_empty()
            && self.refused_repo_keys.is_empty()
            && self.unsupported.is_empty()
            && self.file_errors.is_empty()
            && self.attribution_warnings.is_empty()
    }

    pub fn merge(&mut self, other: ParseReport) {
        self.unknown_keys.extend(other.unknown_keys);
        self.refused_repo_keys.extend(other.refused_repo_keys);
        self.unsupported.extend(other.unsupported);
        self.file_errors.extend(other.file_errors);
        self.attribution_warnings.extend(other.attribution_warnings);
        self.folder_skips.extend(other.folder_skips);
    }
}
