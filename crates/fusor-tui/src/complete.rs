//! File names for the `@` at the cursor. One walk per popup, with both the walk and
//! the search off the input thread. Nothing opens the files or expands them on send.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crossterm::event::KeyCode;
use fusor_tools::IgnoreMatcher;
use tokio::sync::oneshot;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::commands::{Controls, ToolCwd};
use crate::editor::Editor;

type Query = (String, oneshot::Sender<Vec<String>>);

/// One worker keeps the paths until the popup closes. Dropping it stops an unfinished
/// walk and closes the request channel.
struct Search {
    /// The base of the displayed paths, which Bash can leave while the popup is open.
    base: PathBuf,
    tool_cwd: ToolCwd,
    queries: mpsc::Sender<Query>,
    _cancel: DropGuard,
}

impl Search {
    fn new(ctl: &Controls) -> Self {
        let root = ctl.policy.project_root.clone();
        let base = (ctl.tool_cwd)();
        let cwd = base.clone();
        let home = ctl.policy.home.clone();
        let fusor = ctl.policy.fusor_dir.clone();
        let ignored = ctl.overlay.ignored();
        let (queries, rx) = mpsc::channel::<Query>();
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            let (Ok(root), Ok(cwd)) = (root.canonicalize(), cwd.canonicalize()) else {
                return;
            };
            let canonical = |p: PathBuf| p.canonicalize().unwrap_or(p);
            let paths: Vec<_> = IgnoreMatcher::completion_files(
                &root,
                &canonical(home),
                &canonical(fusor),
                ignored.as_ref(),
                &cancel,
            )
            .into_iter()
            .filter_map(|p| relative_path(&p, &cwd))
            .collect();
            for (query, reply) in rx {
                // A newer keystroke drops the previous receiver.
                if !reply.is_closed() {
                    let _ = reply.send(matches(&paths, &query));
                }
            }
        });
        Self {
            base,
            tool_cwd: ctl.tool_cwd.clone(),
            queries,
            _cancel: guard,
        }
    }

    /// Keep the selected file if Bash changed directories while the popup was open.
    fn insertion(&self, mut path: &str) -> Option<String> {
        let cwd = (self.tool_cwd)();
        if cwd == self.base {
            return Some(path.to_owned());
        }
        // Undo the leading ../ components without traversing a possibly moved directory.
        let mut dir = self.base.as_path();
        while let Some(rest) = path.strip_prefix("../") {
            dir = dir.parent()?;
            path = rest;
        }
        relative_path(&dir.join(path), &cwd)
    }
}

/// The lead resolves paths from its working directory, even when the walk starts above it.
fn relative_path(path: &Path, cwd: &Path) -> Option<String> {
    for (up, dir) in cwd.ancestors().enumerate() {
        if let Ok(rest) = path.strip_prefix(dir) {
            return Some("../".repeat(up) + rest.to_str()?);
        }
    }
    None
}

#[derive(Default)]
pub struct Files {
    search: Option<Search>,
    pending: Option<oneshot::Receiver<Vec<String>>>,
    /// The chars after the opening `@` that the selected path will replace.
    query: Range<usize>,
    /// A Tab or Enter pressed while the walk or search was still running.
    accept: bool,
    pub paths: Vec<String>,
    pub selected: usize,
}

impl Files {
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Start only on a typed `@` at the start of a word, outside slash commands.
    pub fn edit(&mut self, editor: &Editor, ctl: Option<&Controls>, typed_at: bool) {
        if self.search.is_none() && !typed_at {
            return;
        }
        // After a quick Tab, leave subsequent typing outside the replacement.
        if self.accept && editor.cursor() >= self.query.end {
            return;
        }
        let word = editor
            .before()
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("");
        let Some(query) = word.strip_prefix('@') else {
            self.close();
            return;
        };
        if self.search.is_none() && query.is_empty() && !editor.text().starts_with('/') {
            self.search = ctl.map(Search::new);
        }
        if let Some(search) = &self.search {
            let (tx, rx) = oneshot::channel();
            let _ = search.queries.send((query.to_owned(), tx));
            self.query = editor.cursor() - query.chars().count()..editor.cursor();
            self.pending = Some(rx);
            self.paths.clear();
            self.selected = 0;
            self.accept = false;
        }
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn open(&self) -> bool {
        self.waiting() || !self.paths.is_empty()
    }

    /// Wake the UI for this query only. A new edit or Esc drops the old receiver.
    pub async fn receive(&mut self, editor: &mut Editor) {
        let Some(rx) = &mut self.pending else {
            return std::future::pending().await;
        };
        let Ok(paths) = rx.await else {
            self.close();
            return;
        };
        self.pending = None;
        self.paths = paths;
        if self.accept {
            self.insert(editor);
        }
    }

    fn insert(&mut self, editor: &mut Editor) {
        if let Some(search) = &self.search
            && let Some(path) = self.paths.get(self.selected)
            && let Some(path) = search.insertion(path)
        {
            editor.replace(self.query.clone(), &path);
        }
        self.close();
    }

    /// Only an open popup takes keys from the editor or the held landing.
    pub fn key(&mut self, editor: &mut Editor, code: KeyCode) -> bool {
        if !self.open() {
            return false;
        }
        match code {
            KeyCode::Esc => self.close(),
            KeyCode::Tab | KeyCode::Enter if self.waiting() => self.accept = true,
            KeyCode::Tab | KeyCode::Enter => self.insert(editor),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.paths.len().saturating_sub(1))
            }
            _ => return false,
        }
        true
    }
}

/// Case-insensitive subsequences, preferring contiguous matches, then shorter paths.
fn matches(paths: &[String], query: &str) -> Vec<String> {
    const LIMIT: usize = 100;
    let query = query.to_lowercase();
    let mut hits = Vec::new();
    for path in paths {
        let lower = path.to_lowercase();
        let mut chars = lower.chars();
        if query.chars().all(|c| chars.any(|p| p == c)) {
            hits.push((!lower.contains(&query), path.len(), path));
        }
    }
    if hits.len() > LIMIT {
        hits.select_nth_unstable(LIMIT);
        hits.truncate(LIMIT);
    }
    hits.sort_unstable();
    hits.into_iter().map(|(_, _, p)| p.clone()).collect()
}
