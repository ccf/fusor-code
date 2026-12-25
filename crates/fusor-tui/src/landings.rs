//! Held landings, resolved in place: a held or tree-moved landing shows as a prompt row above
//! the input. Tab puts the row in front, and then its keys view it, apply it, revert it (after
//! asking once more) or put it off; until then the person's letters go to their draft, since
//! the row can stay up while they go on chatting. `/land` lists every landing of the session
//! with its state.
//!
//! The rows come from [`Landings::list`], polled beside the task panel. A resolve runs on its
//! own task through [`Landings::resolve`] with [`Resolver::User`], so the chat keeps drawing
//! while it lands, and its outcome is noted in the transcript.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_secrets::Scanner;
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::events::{flag_kind, hold_reason};
use fusor_supervisor::flags::paths_of;
use fusor_supervisor::landing::{
    JournalLandings, LandingError, LandingInfo, LandingOutcome, LandingState, Resolution, Resolver,
    RevertOutcome, inspection_note, journal_landings, reason_lines,
};
use fusor_supervisor::{RunReport, Supervisor, reconcile};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::approvals::{PAUSE, typing};
use crate::delegation::{file_error, hold_text, paths, plain, shown_json, shown_text};

/// A resolve that finished: the landing, what was asked and how it ended.
pub type Resolved = (LandingId, Resolution, Result<LandingOutcome, LandingError>);

/// How much of a held landing's reason its row shows, so that the row fits a normal window.
const REASON_CHARS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reported {
    Held,
    Landed,
    Reverted,
    Abandoned,
}

/// The session's landings as the chat shows them.
#[derive(Default)]
pub struct LandingView {
    scanner: Option<Scanner>,
    /// Every landing, as last polled.
    list: Vec<LandingInfo>,
    /// A scout-only resume can display a previous run's journal but cannot
    /// act on it without reopening the original private copy.
    read_only: Option<String>,
    /// Held landings the person put off with `l`; `/land` brings them back.
    later: BTreeSet<LandingId>,
    /// A revert waiting for the person's yes.
    confirm: Option<LandingId>,
    /// Whether the person pressed Tab to act on the row, so its letters act.
    focused: bool,
    /// The resolve running now.
    running: Option<(LandingId, Resolution)>,
    /// The journal can publish the result before the worker returns it.
    reported: Option<Reported>,
    /// A resolve asked for, which the chat starts.
    request: Option<(LandingId, Resolution)>,
    /// The landing whose row was last shown, so a new one is noticed once.
    shown: Option<LandingId>,
    /// Set when a row appears while the person types: until they pause for [`PAUSE`] after
    /// this instant, their keys go to the draft.
    guard: Option<Instant>,
    /// The landing whose row the last frame showed, and whether it asked about a revert.
    /// Only what the person has seen is applied or reverted.
    drawn: Option<(LandingId, bool)>,
    /// Whether the last frame rendered held the row whole.
    whole: Cell<bool>,
}

impl LandingView {
    pub(crate) fn new(scanner: Option<&Scanner>) -> Self {
        Self {
            scanner: scanner.cloned(),
            ..Self::default()
        }
    }

    pub(crate) fn restore(&mut self, sup: &Supervisor, id: &SessionId) {
        self.read_only = sup.private_unavailable().then(|| id.tag());
        self.update(sup.landings().list(), None);
    }

    /// Takes the landings as they are now. Returns whether a held landing's row has just
    /// appeared, for the bell.
    pub fn update(&mut self, list: Vec<LandingInfo>, last_key: Option<Instant>) -> bool {
        self.list = list;
        let held: BTreeSet<LandingId> = self.held().map(|l| l.id).collect();
        self.later.retain(|id| held.contains(id));
        if self.confirm.is_some_and(|id| !held.contains(&id)) {
            self.confirm = None;
        }
        let now = self.current().map(|l| l.id);
        if now.is_none() || now == self.shown {
            self.shown = now;
            return false;
        }
        self.shown = now;
        self.focused = false;
        let at = Instant::now();
        if typing(last_key, at) {
            self.guard = Some(at);
        }
        true
    }

    fn held(&self) -> impl Iterator<Item = &LandingInfo> {
        self.list
            .iter()
            .filter(|l| matches!(l.state, LandingState::Held(_)))
    }

    /// The task can still have a hold when the person has put its card off.
    /// A partial write on a combined landing cannot be attributed to one task.
    pub(crate) fn held_task(&self, id: fusor_protocol::task::TaskId) -> Option<&'static str> {
        self.held().find_map(|l| {
            if self.running.is_some_and(|(running, _)| running == l.id) {
                return None;
            }
            let includes = match &l.kind {
                LandingKind::Merge { task, .. } => *task == id,
                LandingKind::Final { tasks, .. } => tasks.contains(&id),
                LandingKind::Revert { .. } => false,
            };
            includes.then_some(if l.landed.is_empty() {
                "not in folder"
            } else {
                "check folder"
            })
        })
    }

    /// Held landings left for later on exit, including those put off with `l`. A resolve
    /// in progress will report its own outcome.
    pub fn held_ids(&self) -> Vec<LandingId> {
        self.held()
            .map(|l| l.id)
            .filter(|id| self.running.is_none_or(|(running, _)| running != *id))
            .collect()
    }

    /// The held landing the row shows: the oldest not put off.
    pub fn current(&self) -> Option<&LandingInfo> {
        if self.read_only.is_some() {
            return None;
        }
        self.held().find(|l| !self.later.contains(&l.id))
    }

    /// On resume the oldest actionable hold has its normal prompt row again.
    pub fn resume_note(&self) -> Option<String> {
        if let Some(tag) = &self.read_only {
            let id = self.held().next()?.id;
            return Some(format!(
                "{id} is still held. Use /land to list it or inspect the saved change with `fusor land diff {tag}/{id}`."
            ));
        }
        let id = self.current()?.id;
        Some(format!(
            "{id} is still held. Press Tab to review it or use /land to list all landings."
        ))
    }

    /// The prompt row's text, when there is one.
    pub fn row(&self) -> Option<String> {
        if let Some((id, r)) = self.running {
            return Some(match r {
                Resolution::Apply => format!("{id}: applying…"),
                Resolution::Revert => format!("{id}: reverting…"),
            });
        }
        if let Some(id) = self.confirm {
            let wrote = self.list.iter().any(|l| l.id == id && !l.landed.is_empty());
            return Some(format!(
                "revert {id}? It undoes {} on the integration branch{}  [y]es [n]o",
                self.what(id),
                if wrote {
                    " and restores the files it wrote in your tree"
                } else {
                    ""
                }
            ));
        }
        let l = self.current()?;
        let LandingState::Held(h) = &l.state else {
            return None;
        };
        // The reason can name every file; `v` and `/land` have all of it.
        let mut why = shown_reason(h, self.scanner.as_ref());
        if let Some((end, _)) = why.char_indices().nth(REASON_CHARS) {
            why.truncate(end);
            why.push('…');
        }
        Some(format!(
            "{} held: {why}  {}",
            l.id,
            if self.focused {
                "[v]iew [a]pply [r]evert [l]ater [Esc]"
            } else {
                "Tab: [v]iew [a]pply [r]evert [l]ater"
            }
        ))
    }

    /// What landing `id` carries, in a few words.
    fn what(&self, id: LandingId) -> String {
        match self.list.iter().find(|l| l.id == id).map(|l| &l.kind) {
            Some(LandingKind::Merge { task, .. }) => format!("{task}'s merge"),
            _ => "the landing".into(),
        }
    }

    /// The renderer says whether its frame holds the row whole.
    pub(crate) fn rendered(&self, whole: bool) {
        self.whole.set(whole);
    }

    /// The row in place of one that does not fit while its letters act. Esc still closes it.
    pub(crate) fn too_small(&self, width: u16) -> Option<&'static str> {
        const LONG: &str = "window too small to confirm · esc";
        (self.confirm.is_some() || self.focused).then(|| {
            if LONG.chars().count() <= usize::from(width) {
                LONG
            } else {
                "too small · esc"
            }
        })
    }

    /// The frame last rendered reached the terminal.
    pub(crate) fn drawn(&mut self) {
        self.drawn = match self.confirm {
            _ if !self.whole.get() => None,
            Some(id) => Some((id, true)),
            None => self.current().map(|l| (l.id, false)),
        };
    }

    /// The editor or an approval prompt took over. Tab must put the row in front again.
    pub fn clear_focus(&mut self) {
        self.focused = false;
    }

    /// The revert has to be asked for again.
    pub(crate) fn close_question(&mut self) {
        self.confirm = None;
    }

    pub(crate) fn confirming_revert(&self) -> bool {
        self.confirm.is_some()
    }

    /// A running apply or revert replaces the question with a progress row.
    pub(crate) fn offers_actions(&self) -> bool {
        self.running.is_none() && self.current().is_some()
    }

    /// Esc returns to the editor instead of interrupting the lead.
    pub(crate) fn owns_escape(&self) -> bool {
        self.running.is_none()
            && (self.confirming_revert() || self.focused && self.current().is_some())
    }

    /// Whether the row takes `key` now: a revert is waiting for its answer, the row is in
    /// front, or the key is the Tab that puts it there, pressed not while the row had just
    /// appeared mid-typing.
    pub fn takes_key(&self, key: &KeyEvent, now: Instant) -> bool {
        let guarded = self
            .guard
            .is_some_and(|t| now.saturating_duration_since(t) < PAUSE);
        self.owns_escape() || (key.code == KeyCode::Tab && !guarded && self.offers_actions())
    }

    /// A key for the row. Returns whether it took it, and the lines it writes to the
    /// transcript.
    pub fn on_key(&mut self, key: KeyEvent) -> (bool, Vec<String>) {
        if let Some(id) = self.confirm {
            match key.code {
                KeyCode::Char('y' | 'Y') if self.drawn == Some((id, true)) => {
                    self.confirm = None;
                    self.request = Some((id, Resolution::Revert));
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => self.confirm = None,
                _ => {}
            }
            // Until the person answers, no other key does anything.
            return (true, Vec::new());
        }
        let Some(l) = self.current() else {
            return (false, Vec::new());
        };
        let id = l.id;
        if !self.focused {
            if key.code == KeyCode::Tab {
                self.focused = true;
                return (true, Vec::new());
            }
            return (false, Vec::new());
        }
        match key.code {
            KeyCode::Char('v') => (true, details(l, true, self.scanner.as_ref())),
            // Swallowed: the person meant an answer, not text.
            KeyCode::Char('a') if self.drawn.is_none_or(|(shown, _)| shown != id) => {
                (true, Vec::new())
            }
            KeyCode::Char('a') => {
                self.focused = false;
                self.request = Some((id, Resolution::Apply));
                (true, Vec::new())
            }
            KeyCode::Char('r') => {
                self.focused = false;
                self.confirm = Some(id);
                (true, Vec::new())
            }
            KeyCode::Char('l') => {
                self.focused = false;
                self.later.insert(id);
                (
                    true,
                    vec![format!("{id} left held; /land lists it and shows it again")],
                )
            }
            KeyCode::Esc | KeyCode::Tab => {
                self.focused = false;
                (true, Vec::new())
            }
            // Any other key goes back to typing, and to the draft.
            _ => {
                self.focused = false;
                (false, Vec::new())
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn ask_revert(&mut self) {
        self.confirm = self.current().map(|l| l.id);
    }

    /// As if the person had not pressed a key for [`PAUSE`] since the row appeared.
    #[cfg(test)]
    pub(crate) fn pause(&mut self) {
        self.guard = None;
    }

    /// The resolve the person asked for, which the chat starts; marked as running.
    pub fn take_request(&mut self) -> Option<(LandingId, Resolution)> {
        let r = self.request.take()?;
        self.reported = None;
        self.running = Some(r);
        Some(r)
    }

    /// The revert worker knows which later landings must be reverted
    /// first. Its journal entry can only say there was a conflict.
    pub(crate) fn show_report(&mut self, id: LandingId, what: Reported) -> bool {
        if let Some((running, action)) = self.running
            && id == running
        {
            if action == Resolution::Revert && what == Reported::Abandoned {
                return false;
            }
            self.reported = Some(what);
        }
        true
    }

    pub(crate) fn already_reported(&self, done: &Resolved) -> bool {
        matches!(
            (self.reported, &done.2),
            (Some(Reported::Held), Ok(LandingOutcome::Held { .. }))
                | (Some(Reported::Landed), Ok(LandingOutcome::Landed { .. }))
                | (
                    Some(Reported::Reverted),
                    Ok(LandingOutcome::Reverted(
                        RevertOutcome::Reverted { .. }
                            | RevertOutcome::TreeMoved { .. }
                            | RevertOutcome::RestoreFailed { .. }
                    ))
                )
        )
    }

    /// A resolve finished: the line that says how.
    pub fn resolved(&mut self, done: &Resolved) -> String {
        self.running = None;
        let (id, r, out) = done;
        // Paths and errors can contain control characters. This line also goes straight
        // to the terminal when the chat ends.
        let scanner = self.scanner.as_ref();
        shown_text(&outcome_text(*id, *r, out, scanner), scanner)
    }

    /// `/land`: every landing with its state and the reasons it is held; the landings put
    /// off with `l` show again.
    pub fn list_lines(&mut self) -> Vec<String> {
        self.later.clear();
        self.shown = None;
        let mut out = self.listing();
        if let Some(tag) = &self.read_only
            && !self.list.is_empty()
        {
            out.push("The original private copy is unavailable for edits here.".into());
            for l in self.held() {
                out.push(format!(
                    "Inspect the saved change with `fusor land diff {tag}/{}`.",
                    l.id
                ));
            }
        } else if self.held().next().is_some() {
            out.push("a held landing's row takes Tab: [v]iew [a]pply [r]evert [l]ater".into());
        }
        out
    }

    pub(crate) fn held_on_exit(&self, id: LandingId) -> String {
        if let Some(tag) = &self.read_only {
            format!("{id} stays held. Inspect it with `fusor land diff {tag}/{id}`.")
        } else {
            format!(
                "{id} stays held: once this session ends, `fusor land list` shows it and `fusor \
                 land apply` lands it"
            )
        }
    }

    /// The landing details shared by the live and journal listings.
    fn listing(&self) -> Vec<String> {
        if self.list.is_empty() {
            return vec!["no landings in this session yet".into()];
        }
        let mut out = vec![format!("landings ({}):", self.list.len())];
        for l in &self.list {
            out.extend(details(l, false, self.scanner.as_ref()));
        }
        out
    }
}

/// A session's journal, or `None` when the supervisor never wrote to it: a lead that
/// runs alone journals only its mode switches.
fn entries(store: &SessionStore, id: &SessionId) -> Result<Option<Vec<JournalEntry>>, String> {
    let journal = store.read_journal(id).map_err(|e| e.to_string())?;
    if !reconcile::has_supervisor_records(&journal) {
        return Ok(None);
    }
    Ok(Some(journal.into_iter().map(|r| r.entry).collect()))
}

/// Keep the states for the way back: a report groups queued and interrupted
/// landings with the held ones.
pub(crate) struct Outstanding {
    pub report: RunReport,
    pub landings: Vec<LandingInfo>,
}

/// A session that never delegated has no supervisor records. A remembered session must
/// have them.
pub(crate) fn outstanding(
    store: &SessionStore,
    id: &SessionId,
) -> Result<Option<Outstanding>, String> {
    let Some(entries) = entries(store, id)? else {
        return Ok(None);
    };
    let landings = journal_landings(&entries)
        .map_err(|e| e.to_string())?
        .landings;
    let report = RunReport::from_journal(&entries, &landings);
    Ok(Some(Outstanding { report, landings }))
}

/// A session's landings from its journal when delegation is off. `None` when it has none.
fn from_journal(store: &SessionStore, id: &SessionId) -> Result<Option<JournalLandings>, String> {
    let Some(entries) = entries(store, id)? else {
        return Ok(None);
    };
    let j = journal_landings(&entries).map_err(|e| e.to_string())?;
    Ok((!j.landings.is_empty()).then_some(j))
}

/// Where to find a held landing when the supervisor could not be started.
pub fn held_notes(store: &SessionStore, id: &SessionId) -> Vec<String> {
    match from_journal(store, id) {
        Ok(None) => Vec::new(),
        Ok(Some(j)) => j
            .landings
            .iter()
            .filter(|l| matches!(l.state, LandingState::Held(_)))
            .map(|l| {
                if let Some(note) = inspection_note(&id.tag(), l, j.private_history) {
                    return note;
                }
                let addr = format!("{}/{}", id.tag(), l.id);
                format!(
                    "{addr} is still held; /land lists it. Use /quit to release the session lock \
                     before running `fusor land apply {addr}`."
                )
            })
            .collect(),
        Err(e) => vec![format!(
            "cannot read this session's landings ({e}); `fusor land list` shows them"
        )],
    }
}

/// What ending a session without delegation says of the landings its journal still holds:
/// each one's address and the shell commands that resolve it once the session has ended.
/// Nothing when it holds none or its journal cannot be read (the resume note said so).
pub fn stays_held_notes(store: &SessionStore, id: &SessionId) -> Vec<String> {
    let Ok(Some(j)) = from_journal(store, id) else {
        return Vec::new();
    };
    j.landings.iter()
        .filter(|l| matches!(l.state, LandingState::Held(_)))
        .map(|l| {
            if let Some(note) = inspection_note(&id.tag(), l, j.private_history) {
                return note;
            }
            let addr = format!("{}/{}", id.tag(), l.id);
            format!(
                "{addr} stays held. Inspect it with `fusor land diff {addr}`. If the original folder and history still match, use `fusor land apply {addr}` or `fusor land revert {addr}`."
            )
        })
        .collect()
}

/// `/land` in a session without delegation: the landings its journal records, each held one
/// with the commands that resolve it, or `None` when it has none.
pub fn journal_lines(
    store: &SessionStore,
    id: &SessionId,
    scanner: Option<&Scanner>,
) -> Option<Vec<String>> {
    let j = match from_journal(store, id) {
        Ok(list) => list?,
        Err(e) => {
            return Some(vec![format!(
                "cannot read this session's landings ({e}); `fusor land list` shows them"
            )]);
        }
    };
    let view = LandingView {
        list: j.landings,
        ..LandingView::new(scanner)
    };
    let mut out = view.listing();
    let mut instructions = false;
    for l in view.held() {
        if let Some(note) = inspection_note(&id.tag(), l, j.private_history) {
            out.push(note);
            continue;
        }
        let addr = format!("{}/{}", id.tag(), l.id);
        out.push(format!("  `fusor land diff {addr}` shows the saved change"));
        if !instructions {
            out.push("Use /quit to release the session lock before applying or reverting.".into());
            instructions = true;
        }
        out.push(format!("  `fusor land apply {addr}` lands {}", l.id));
        out.push(format!("  `fusor land revert {addr}` reverts {}", l.id));
    }
    Some(out)
}

/// `L1 (t1)`, or `L2 (final)`.
fn label(l: &LandingInfo) -> String {
    match &l.kind {
        LandingKind::Merge { task, .. } => format!("{} ({task})", l.id),
        LandingKind::Final { .. } => format!("{} (final)", l.id),
        LandingKind::Revert { of, .. } => format!("{} (revert of {of})", l.id),
    }
}

/// Keep names literal and scan before quoting or clipping. A name can itself
/// contain quotes, brackets or a newline.
fn shown_reason(reason: &HoldReason, scanner: Option<&Scanner>) -> String {
    let name = |p: &std::path::Path| shown_text(&p.to_string_lossy(), scanner);
    match reason {
        HoldReason::TreeMoved { paths, .. } => {
            let names: Vec<_> = paths.iter().map(|p| name(p)).collect();
            format!("the tree changed under it at {names:?}")
        }
        HoldReason::Flagged(flags) => {
            let mut labels = Vec::new();
            for flag in flags {
                let mut label = flag_kind(flag);
                for path in paths_of(flag) {
                    label.push_str(&format!(" {:?}", name(path)));
                }
                labels.push(label);
            }
            format!("flagged: {}", labels.join(", "))
        }
        _ => shown_text(&hold_reason(reason), scanner),
    }
}

fn state_text(s: &LandingState, scanner: Option<&Scanner>) -> String {
    match s {
        LandingState::Queued => "queued".into(),
        LandingState::Held(h) => format!("held: {}", shown_reason(h, scanner)),
        LandingState::Landed => "landed".into(),
        LandingState::Reverted => "reverted".into(),
        LandingState::Interrupted => "interrupted mid-write; a reconcile settles it".into(),
    }
}

/// Both `/land` and `v` show the reasons in full. The latter also lists written files.
fn details(l: &LandingInfo, written: bool, scanner: Option<&Scanner>) -> Vec<String> {
    let mut out = vec![format!("{} {}", label(l), state_text(&l.state, scanner))];
    if let LandingState::Held(h) = &l.state {
        for line in reason_lines(h, &l.flags) {
            let text = if let Some(json) = line.strip_prefix("flag ")
                && let Ok(flag) = serde_json::from_str(json)
            {
                format!("flag {}", shown_json(flag, scanner))
            } else {
                shown_text(&line, scanner)
            };
            out.push(format!("    {text}"));
        }
    }
    if written {
        for path in &l.landed {
            let name = shown_text(&path.to_string_lossy(), scanner);
            out.push(format!("    written {name}"));
        }
    }
    out
}

/// How a resolve ended, in one line.
pub fn outcome_text(
    id: LandingId,
    r: Resolution,
    out: &Result<LandingOutcome, LandingError>,
    scanner: Option<&Scanner>,
) -> String {
    let verb = match r {
        Resolution::Apply => "applied",
        Resolution::Revert => "reverted",
    };
    match out {
        Err(e) => format!("↳ {id} not {verb}: {}", plain(&e.to_string())),
        Ok(LandingOutcome::Landed {
            paths: p,
            not_landed,
            ..
        }) => {
            let mut s = format!("↳ {id} landed in your working tree");
            if !p.is_empty() {
                s.push_str(&format!(": {}", paths(p)));
            }
            if !not_landed.is_empty() {
                s.push_str(&format!("; not written: {}", paths(not_landed)));
            }
            s
        }
        Ok(LandingOutcome::Held { reason, .. }) => {
            let why = match reason {
                HoldReason::WriteFailed { .. } => hold_text(reason),
                _ => shown_reason(reason, scanner),
            };
            format!("↳ {id} is still held: {why}")
        }
        Ok(LandingOutcome::Reverted(rv)) => match rv {
            RevertOutcome::Reverted { restored, .. } if restored.is_empty() => {
                format!("↳ {id} reverted; your tree had nothing of it to restore")
            }
            RevertOutcome::Reverted { restored, .. } => {
                format!("↳ {id} reverted; restored {}", paths(restored))
            }
            RevertOutcome::TreeMoved { paths: p, .. } => format!(
                "↳ {id} reverted on the integration branch; these files changed since it \
                 landed and were left as they are: {}",
                paths(p)
            ),
            RevertOutcome::RestoreFailed {
                error, unrestored, ..
            } => format!(
                "↳ {id} reverted on the integration branch, but restoring failed ({}); \
                 still as landed: {}",
                file_error(error, unrestored),
                paths(unrestored)
            ),
            RevertOutcome::RevertFirst { later, .. } => {
                let l: Vec<String> = later.iter().map(ToString::to_string).collect();
                format!(
                    "↳ {id} not reverted: revert {} first, which change the same files",
                    l.join(", ")
                )
            }
        },
    }
}

/// Sends a resolve's outcome once: the one it ended with, or, when its task dies first, an
/// error saying so, so the row never waits on it for good.
pub(crate) struct Report {
    tx: mpsc::UnboundedSender<Resolved>,
    what: Option<(LandingId, Resolution)>,
}

impl Report {
    pub(crate) fn new(tx: mpsc::UnboundedSender<Resolved>, id: LandingId, r: Resolution) -> Self {
        Self {
            tx,
            what: Some((id, r)),
        }
    }

    fn send(mut self, out: Result<LandingOutcome, LandingError>) {
        if let Some((id, r)) = self.what.take() {
            let _ = self.tx.send((id, r, out));
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if let Some((id, r)) = self.what.take() {
            let e = LandingError::Failed("the resolve stopped before it finished".into());
            let _ = self.tx.send((id, r, Err(e)));
        }
    }
}

/// Runs the person's resolves against the supervisor's landings, one task each.
pub struct Driver {
    sup: Arc<Supervisor>,
    tasks: JoinSet<()>,
    tx: mpsc::UnboundedSender<Resolved>,
    rx: mpsc::UnboundedReceiver<Resolved>,
}

impl Driver {
    pub fn new(sup: Arc<Supervisor>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            sup,
            tasks: JoinSet::new(),
            tx,
            rx,
        }
    }

    /// Every landing of the session now.
    pub fn list(&self) -> Vec<LandingInfo> {
        self.sup.landings().list()
    }

    /// Starts resolving landing `id` as the person asked.
    pub fn start(&mut self, (id, r): (LandingId, Resolution)) {
        let (sup, report) = (self.sup.clone(), Report::new(self.tx.clone(), id, r));
        self.tasks.spawn(async move {
            let out = sup.landings().resolve(id, r, Resolver::User).await;
            report.send(out);
        });
    }

    /// The next resolve to finish, or none when all have been reported.
    pub async fn next(&mut self) -> Option<Resolved> {
        // Report sends once before each task exits, even on panic. Take its result
        // without another await so a cancelled select branch cannot lose it.
        let _ = self.tasks.join_next().await?;
        Some(self.rx.try_recv().expect("each resolve reports once"))
    }
}

#[cfg(test)]
mod tests;
