//! The input editor: the text the person is typing, its cursor, and the messages they sent
//! before.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// The text being typed, newlines included, and the cursor, as a char index into it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Editor {
    text: String,
    /// In chars, `0..=text.chars().count()`.
    cursor: usize,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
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
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    pub fn insert(&mut self, c: char) {
        let at = self.byte(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor -= 1;
        let at = self.byte(self.cursor);
        self.text.remove(at);
    }

    pub fn delete(&mut self) {
        if self.cursor < self.len() {
            let at = self.byte(self.cursor);
            self.text.remove(at);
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

    fn before(&self) -> &str {
        &self.text[..self.byte(self.cursor)]
    }

    /// Deletes from the start of the text to the cursor.
    pub fn clear_to_start(&mut self) {
        let at = self.byte(self.cursor);
        self.text.drain(..at);
        self.cursor = 0;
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
/// store's directory.
pub fn history_path(fusor_dir: &Path, project_root: &Path) -> PathBuf {
    let name: String = project_root
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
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
        let mut entries: Vec<String> = path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .map(|s| {
                s.lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect()
            })
            .unwrap_or_default();
        let extra = entries.len().saturating_sub(HISTORY_KEEP);
        entries.drain(..extra);
        Self {
            entries,
            path,
            ..Self::default()
        }
    }

    /// A message just sent. The walk ends; a repeat of the last entry is not kept twice.
    pub fn push(&mut self, text: &str) {
        self.at = None;
        if self.entries.last().map(String::as_str) == Some(text) {
            return;
        }
        self.entries.push(text.to_owned());
        let extra = self.entries.len().saturating_sub(HISTORY_KEEP);
        self.entries.drain(..extra);
        self.save();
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

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let mut body = String::new();
        for e in &self.entries {
            if let Ok(line) = serde_json::to_string(e) {
                body.push_str(&line);
                body.push('\n');
            }
        }
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(path)?
                .write_all(body.as_bytes())
        };
        // History is a convenience: a failed save loses nothing the session needs.
        let _ = write();
    }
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
}
