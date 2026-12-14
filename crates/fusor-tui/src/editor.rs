//! The input editor: the text the person is typing, its cursor, and the messages they sent
//! before.

use std::borrow::Cow;
use std::fs;
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The text being typed, newlines included, and the cursor, as a char index into it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Editor {
    text: String,
    /// In chars, `0..=text.chars().count()`.
    cursor: usize,
    /// Pastes in text order: byte range in the full text and number of lines.
    pastes: Vec<(Range<usize>, usize)>,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Keep trailing whitespace in drafts containing a paste, even a single line.
    pub fn message(&self) -> &str {
        if self.pastes.is_empty() {
            self.text.trim_end()
        } else {
            &self.text
        }
    }

    /// The cursor, in chars from the start.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Empties the editor and returns what it held.
    pub fn take(&mut self) -> String {
        std::mem::take(self).text
    }

    pub fn insert(&mut self, c: char) {
        self.replace(self.cursor..self.cursor, c.encode_utf8(&mut [0; 4]));
    }

    pub fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let bytes = self.replace(self.cursor..self.cursor, text);
        self.pastes.push((bytes, text.lines().count()));
        self.pastes.sort_by_key(|(range, _)| range.start);
    }

    /// Only the renderer sees the labels. Moving inside a paste reveals it for editing.
    pub fn display(&self) -> Cow<'_, Self> {
        let mut folded = self
            .pastes
            .iter()
            .filter(|(_, lines)| *lines > 10)
            .peekable();
        if folded.peek().is_none() {
            return Cow::Borrowed(self);
        }
        let at = self.byte(self.cursor);
        let mut cursor = at;
        let mut text = String::new();
        let mut start = 0;
        for (range, lines) in folded {
            if range.start < at && at < range.end {
                continue;
            }
            let label = format!("[pasted {lines} lines]");
            text.push_str(&self.text[start..range.start]);
            text.push_str(&label);
            start = range.end;
            if at >= range.end {
                cursor = cursor - range.len() + label.len();
            }
        }
        text.push_str(&self.text[start..]);
        Cow::Owned(Self {
            cursor: text[..cursor].chars().count(),
            text,
            pastes: Vec::new(),
        })
    }

    /// Replaces a range of chars, keeping any text from its end to the cursor in place.
    /// Edits before a paste move its label with it and edits within it leave it expanded.
    pub fn replace(&mut self, chars: Range<usize>, text: &str) -> Range<usize> {
        let start = self.byte(chars.start);
        let end = if chars.is_empty() {
            start
        } else {
            self.byte(chars.end)
        };
        self.pastes.retain_mut(|(range, _)| {
            if range.start >= end {
                range.start = range.start - (end - start) + text.len();
                range.end = range.end - (end - start) + text.len();
                true
            } else {
                range.end <= start
            }
        });
        self.text.replace_range(start..end, text);
        let after = self.cursor.saturating_sub(chars.end);
        self.cursor = chars.start + text.chars().count() + after;
        start..start + text.len()
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.replace(self.cursor - 1..self.cursor, "");
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.len() {
            self.replace(self.cursor..self.cursor + 1, "");
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.len();
    }

    /// Replaces the text with `text`, the cursor at its end.
    pub fn set(&mut self, text: &str) {
        self.pastes.clear();
        self.text = text.to_owned();
        self.cursor = self.len();
    }

    /// Whether the cursor is on the text's first line.
    pub fn on_first_line(&self) -> bool {
        !self.before().contains('\n')
    }

    /// Whether the cursor is on the text's last line.
    pub fn on_last_line(&self) -> bool {
        !self.text[self.byte(self.cursor)..].contains('\n')
    }

    /// Moves the cursor to the line above, at the same column or that line's end.
    pub fn up(&mut self) {
        let (line, col) = self.line_col();
        if line > 0 {
            self.go_to(line - 1, col);
        }
    }

    /// Moves the cursor to the line below, at the same column or that line's end.
    pub fn down(&mut self) {
        let (line, col) = self.line_col();
        if !self.on_last_line() {
            self.go_to(line + 1, col);
        }
    }

    /// The cursor's line and column, in chars.
    pub fn line_col(&self) -> (usize, usize) {
        let before = self.before();
        let line = before.matches('\n').count();
        let col = before.rsplit('\n').next().unwrap_or("").chars().count();
        (line, col)
    }

    fn go_to(&mut self, line: usize, col: usize) {
        let mut at = 0;
        for (i, l) in self.text.split('\n').enumerate() {
            let n = l.chars().count();
            if i == line {
                self.cursor = at + col.min(n);
                return;
            }
            at += n + 1;
        }
    }

    pub fn before(&self) -> &str {
        &self.text[..self.byte(self.cursor)]
    }

    /// Deletes from the start of the text to the cursor.
    pub fn clear_to_start(&mut self) {
        self.replace(0..self.cursor, "");
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// The byte offset of char `n`.
    fn byte(&self, n: usize) -> usize {
        self.text
            .char_indices()
            .nth(n)
            .map_or(self.text.len(), |(i, _)| i)
    }
}

/// How many sent messages the history keeps.
pub const HISTORY_KEEP: usize = 200;

/// Where the history of the repo at `project_root` is kept: one file per repo, in the session
/// store's directory, named by a hash of the repo's full path.
pub fn history_path(fusor_dir: &Path, project_root: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(project_root.as_os_str().as_bytes());
    let name: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    fusor_dir.join("history").join(format!("{name}.jsonl"))
}

/// The messages the person sent in this repo, oldest first, and where Up and Down are in
/// them. Saved as one JSON string per line after every message; a file that cannot be read
/// or written leaves the history to this session.
#[derive(Debug, Default)]
pub struct History {
    entries: Vec<String>,
    path: Option<PathBuf>,
    /// The entry shown, while the person walks the history.
    at: Option<usize>,
    /// What the editor held before the walk began.
    draft: String,
}

impl History {
    pub fn load(path: Option<PathBuf>) -> Self {
        Self {
            entries: path.as_deref().map(read).unwrap_or_default(),
            path,
            ..Self::default()
        }
    }

    /// A message just sent. The walk ends; a repeat of the last entry is not kept twice.
    /// Saved on top of what other chats in the repo have saved since, which this chat then
    /// sees too.
    pub fn push(&mut self, text: &str) {
        self.at = None;
        if let Some(path) = &self.path
            && let Ok(entries) = save(path, text)
        {
            self.entries = entries;
            return;
        }
        // History is a convenience: a failed save leaves it to this session.
        add(&mut self.entries, text);
    }

    /// The entry before the one shown, the draft `current` kept when the walk begins.
    /// `None` with nothing older.
    pub fn prev(&mut self, current: &str) -> Option<&str> {
        let i = match self.at {
            None => {
                self.draft = current.to_owned();
                self.entries.len().checked_sub(1)?
            }
            Some(i) => i.checked_sub(1)?,
        };
        self.at = Some(i);
        Some(&self.entries[i])
    }

    /// The entry after the one shown, or past the newest the draft again. `None` when no
    /// walk is under way.
    pub fn next(&mut self) -> Option<String> {
        let i = self.at? + 1;
        if i < self.entries.len() {
            self.at = Some(i);
            Some(self.entries[i].clone())
        } else {
            self.at = None;
            Some(std::mem::take(&mut self.draft))
        }
    }
}

/// The entries saved at `path`, oldest first, the last [`HISTORY_KEEP`].
fn read(path: &Path) -> Vec<String> {
    let mut entries: Vec<String> = fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default();
    let extra = entries.len().saturating_sub(HISTORY_KEEP);
    entries.drain(..extra);
    entries
}

/// Adds `text` unless it repeats the last entry, keeping the last [`HISTORY_KEEP`].
fn add(entries: &mut Vec<String>, text: &str) {
    if entries.last().map(String::as_str) == Some(text) {
        return;
    }
    entries.push(text.to_owned());
    let extra = entries.len().saturating_sub(HISTORY_KEEP);
    entries.drain(..extra);
}

/// Adds `text` to the history at `path` and returns the history saved. Under a lock on a file
/// beside it, so chats in the same repo add to it in turn; written through a mode 0600
/// temporary file and a rename, so a reader sees the old file or the whole new one.
fn save(path: &Path, text: &str) -> std::io::Result<Vec<String>> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(PathBuf::from(lock_name))?;
    lock.lock()?;
    let mut entries = read(path);
    add(&mut entries, text);
    let mut body = String::new();
    for e in &entries {
        if let Ok(line) = serde_json::to_string(e) {
            body.push_str(&line);
            body.push('\n');
        }
    }
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let written = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()))
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_at_the_cursor() {
        let mut e = Editor::default();
        for c in "héllo".chars() {
            e.insert(c);
        }
        e.left();
        e.left();
        e.backspace();
        assert_eq!(e.text(), "hélo");
        e.home();
        e.delete();
        e.end();
        e.insert('!');
        assert_eq!(e.text(), "élo!");
        e.left();
        e.clear_to_start();
        assert_eq!((e.text(), e.cursor()), ("!", 0));
        assert_eq!(e.take(), "!");
        assert!(e.is_empty());
    }

    #[test]
    fn only_long_pastes_fold_and_their_labels_follow_edits() {
        let mut e = Editor::default();
        let ten = "a\n".repeat(10);
        e.paste(&ten);
        e.insert('b');
        e.insert('\n');
        assert_eq!(e.display().text(), format!("{ten}b\n"));
        e.take();

        let first = "é\n".repeat(11);
        let second = "二\n".repeat(12);
        e.paste(&second);
        e.home();
        e.paste(&first);
        e.insert('!');
        assert_eq!(e.display().text(), "[pasted 11 lines]![pasted 12 lines]");
        assert_eq!(e.display().before(), "[pasted 11 lines]!");
        e.backspace();
        e.left();
        assert_eq!(e.display().text(), format!("{first}[pasted 12 lines]"));
        e.insert('?');
        e.end();
        let edited = first.trim_end().to_owned() + "?\n";
        assert_eq!(e.display().text(), format!("{edited}[pasted 12 lines]"));
        assert_eq!(e.take(), edited + &second);
        assert_eq!(e.display().text(), "");
    }

    #[test]
    fn each_repo_path_has_its_own_history_file() {
        let dir = Path::new("/fusor");
        let a = history_path(dir, Path::new("/work/a-b"));
        let b = history_path(dir, Path::new("/work/a/b"));
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(dir.join("history").as_path()));
        // Fixed length whatever the path's.
        let long = history_path(dir, &Path::new("/work").join("x".repeat(500)));
        assert_eq!(
            long.file_name().unwrap().len(),
            history_path(dir, Path::new("/w"))
                .file_name()
                .unwrap()
                .len()
        );
    }

    #[test]
    fn two_chats_in_one_repo_keep_each_others_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("history").join("repo.jsonl");
        let mut a = History::load(Some(path.clone()));
        let mut b = History::load(Some(path.clone()));
        a.push("from a");
        b.push("from b");
        a.push("again a");
        let mut c = History::load(Some(path.clone()));
        assert_eq!(c.prev(""), Some("again a"));
        assert_eq!(c.prev(""), Some("from b"));
        assert_eq!(c.prev(""), Some("from a"));
        assert_eq!(c.prev(""), None);
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Only the history and its lock are left in the directory.
        let mut names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["repo.jsonl", "repo.jsonl.lock"]);
    }
}
