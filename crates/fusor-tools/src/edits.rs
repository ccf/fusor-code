//! Optional request-local fallback for review when a snapshot fails. The preview
//! may precede a long approval wait, so take the original at the write itself.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fusor_git::Caps;
use rustix::fs::{Mode, OFlags, open, openat};

use crate::{ToolCtx, lock};

/// Raw, local bytes. An absent side is a creation or deletion. Callers must
/// check policy and scan both sides before using any of this as evidence.
#[derive(Clone)]
pub struct RecordedEdit {
    pub before: Option<Arc<[u8]>>,
    pub after: Option<Arc<[u8]>>,
}

impl RecordedEdit {
    fn bytes(&self) -> u64 {
        (self.before.as_deref().unwrap_or_default().len()
            + self.after.as_deref().unwrap_or_default().len()) as u64
    }
}

/// A request's fallback. Passing the handle to a snapshot worker neither
/// inspects nor copies the records on a successful capture.
#[derive(Clone, Default)]
pub struct EditRecording(Arc<Mutex<Edits>>);

#[derive(Default)]
struct Edits {
    // None is sticky. A later write cannot recover a missing original.
    paths: BTreeMap<PathBuf, Option<RecordedEdit>>,
    bytes: u64,
}

pub(crate) enum Original<'a> {
    Create,
    Overwrite(&'a Path),
    Loaded(&'a Path, &'a [u8]),
    Delete,
}

impl EditRecording {
    /// Successful direct changes by project-relative path, excluding reversals.
    pub fn recorded_edits(&self) -> BTreeMap<PathBuf, RecordedEdit> {
        lock(&self.0)
            .paths
            .iter()
            .filter_map(|(path, edit)| {
                let edit = edit.as_ref()?;
                (edit.before != edit.after).then(|| (path.clone(), edit.clone()))
            })
            .collect()
    }

    /// Local only. Suppress these names wherever they occur in other evidence,
    /// including the written and resolved forms of an alias.
    pub fn omitted_edits(&self) -> Vec<PathBuf> {
        lock(&self.0)
            .paths
            .iter()
            .filter(|(_, edit)| edit.is_none())
            .map(|(path, _)| path.clone())
            .collect()
    }
}

impl ToolCtx {
    /// Discard the preceding request's edits and optionally start recording.
    pub fn record_edits(&mut self, enabled: bool) {
        self.edits = enabled.then(Default::default);
    }

    pub fn edit_recording(&self) -> Option<EditRecording> {
        self.edits.clone()
    }

    pub(crate) fn with_edit<T>(
        &self,
        path: &Path,
        original: Original<'_>,
        after: Option<&[u8]>,
        apply: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let Some(edits) = &self.edits else {
            return apply();
        };
        let resolved = match original {
            Original::Create => path
                .parent()
                .zip(path.file_name())
                .and_then(|(dir, name)| Some(dir.canonicalize().ok()?.join(name))),
            Original::Delete => path.canonicalize().ok(),
            Original::Overwrite(target) | Original::Loaded(target, _) => Some(target.to_owned()),
        };
        let target = resolved.as_deref().unwrap_or(path);
        let root = self.edit_root.as_deref();
        let relative = root.and_then(|root| target.strip_prefix(root).ok());
        let written = path
            .strip_prefix(&self.project_root)
            .ok()
            .or_else(|| root.and_then(|root| path.strip_prefix(root).ok()));
        let key = relative.unwrap_or(target);
        let mut edits = lock(&edits.0);
        let caps = Caps::default();
        let prior = edits.paths.get(key);
        // Only the root may have two spellings. Refuse links below it even
        // when a later change or deletion would hide the spelling used.
        let before = (|| {
            let relative = relative?;
            if resolved.is_none() || written != Some(relative) {
                return None;
            }
            if let Some(prior) = prior {
                return Some(prior.as_ref()?.before.clone());
            }
            Some(match original {
                Original::Create => None,
                Original::Loaded(_, bytes) => Some(Arc::from(bytes)),
                Original::Overwrite(_) | Original::Delete => {
                    Some(read_original(root?, relative, caps.per_file)?)
                }
            })
        })();

        // Recording must neither prevent an edit nor count a failed one.
        let result = apply()?;
        let replaced = prior
            .and_then(Option::as_ref)
            .map_or(0, RecordedEdit::bytes);
        edits.bytes -= replaced;
        let change = before.and_then(|before| {
            let n = after.unwrap_or_default().len() as u64;
            let total = edits.bytes + before.as_deref().unwrap_or_default().len() as u64 + n;
            if n > caps.per_file || total > caps.total_streamed {
                return None;
            }
            edits.bytes = total;
            Some(RecordedEdit {
                before,
                after: after.map(Arc::from),
            })
        });
        edits.paths.insert(key.to_owned(), change);
        if relative != written {
            let written = written.unwrap_or(path);
            if let Some(Some(replaced)) = edits.paths.insert(written.to_owned(), None) {
                edits.bytes -= replaced.bytes();
            }
        }
        Ok(result)
    }
}

// Write and delete don't already have the bytes. Refuse links at every
// component and bound the extra read even if the file grows.
fn read_original(root: &Path, path: &Path, limit: u64) -> Option<Arc<[u8]>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let dir = flags | OFlags::DIRECTORY;
    let mut parent = open(root, dir, Mode::empty()).ok()?;
    for component in path.parent()? {
        parent = openat(parent, component, dir, Mode::empty()).ok()?;
    }
    let file = File::from(openat(parent, path.file_name()?, flags, Mode::empty()).ok()?);
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then(|| Arc::from(bytes))
}
