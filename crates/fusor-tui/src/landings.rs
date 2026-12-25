//! Held landings, resolved in place: a held or tree-moved landing shows as a prompt row above
//! the input. Tab puts the row in front, and then its keys view it, apply it, revert it (after
//! asking once more) or put it off; until then the person's letters go to their draft, since
//! the row can stay up while they go on chatting. `/land` lists every landing of the session
//! with its state.
//!
//! The rows come from [`Landings::list`], polled beside the task panel. A resolve runs on its
//! own task through [`Landings::resolve_shown`], so the chat keeps drawing
//! while it lands, and its outcome is noted in the transcript.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_secrets::Scanner;
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::landing::{
    ChatChange, ChatFiles, JournalLandings, LandingError, LandingInfo, LandingOutcome,
    LandingState, Resolution, RevertOutcome, inspection_note, journal_landings,
};
use fusor_supervisor::{RunReport, Supervisor, reconcile};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::approvals::{PAUSE, typing};
use crate::delegation::{file_error, paths, plain, shown_text};
use display::details;
pub(crate) use display::shown_reason;

/// A resolve that finished: the landing, what was asked and how it ended.
pub type Resolved = (LandingId, Resolution, Result<LandingOutcome, LandingError>);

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
    pub(crate) files: ChatFiles,
    /// A scout-only resume can display a previous run's journal but cannot
    /// act on it without reopening the original private copy.
    read_only: Option<String>,
    /// Held landings the person put off with `l`; `/land` brings them back.
    later: BTreeSet<LandingId>,
    /// First openings of the folder question and its revert confirmation.
    opened: BTreeSet<(LandingId, bool)>,
    /// A revert waiting for the person's yes.
    confirm: Option<LandingId>,
    /// Whether the person pressed Tab to act on the row, so its letters act.
    focused: bool,
    /// The resolve running now.
    running: Option<(LandingId, Resolution)>,
    /// The journal can publish the result before the worker returns it.
    reported: Option<Reported>,
    /// A resolve asked for, which the chat starts.
    request: Option<(LandingInfo, Resolution)>,
    /// The landing whose row was last shown, so a new one is noticed once.
    shown: Option<LandingId>,
    /// Set when a row appears while the person types: until they pause for [`PAUSE`] after
    /// this instant, their keys go to the draft.
    guard: Option<Instant>,
    /// First successful draw with these controls. Input can reach us long
    /// after it was read. A clipped card offers only a way back.
    drawn: Option<(Instant, bool)>,
    /// The full version of an overflowing question has already gone into scrollback.
    announced: bool,
    /// None if the last frame showed no folder card at all.
    whole: Cell<Option<bool>>,
}

impl LandingView {
    pub(crate) fn changed(&self, list: &[LandingInfo], files: &ChatFiles) -> bool {
        self.list != list || &self.files != files
    }

    pub(crate) fn new(scanner: Option<&Scanner>) -> Self {
        Self {
            scanner: scanner.cloned(),
            ..Self::default()
        }
    }

    pub(crate) fn restore(&mut self, sup: &Supervisor, id: &SessionId) {
        self.read_only = sup.private_unavailable().then(|| id.tag());
        let (list, files) = sup.landings().list_for_chat();
        self.files = files;
        self.update(list, None);
    }

    /// Takes the landings as they are now. Returns whether a held landing's row has just
    /// appeared, for the bell.
    pub fn update(&mut self, list: Vec<LandingInfo>, last_key: Option<Instant>) -> bool {
        let old = std::mem::replace(&mut self.list, list);
        let held: BTreeSet<LandingId> = self.held().map(|l| l.id).collect();
        self.later.retain(|id| held.contains(id));
        self.opened.retain(|(id, _)| held.contains(id));
        let now = self.current().map(|l| l.id);
        // A previous write can finish or a retry can change the reason
        // without allocating another id. Each queued change can add
        // more writes, even if the warning is already on screen.
        if let Some(current) = self.current()
            && (old.iter().find(|l| l.id == current.id) != Some(current)
                || Self::queued(&old, current.id).ne(Self::queued(&self.list, current.id)))
        {
            self.disarm();
            self.announced = false;
        }
        if now == self.shown {
            return false;
        }
        self.shown = now;
        self.clear_focus();
        self.close_question();
        if now.is_none() {
            return false;
        }
        let at = Instant::now();
        if typing(last_key, at) {
            self.guard = Some(at);
        }
        true
    }

    fn changes(&self, id: LandingId) -> Option<&ChatChange> {
        self.files.get(&id)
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
        self.waiting().collect()
    }

    pub(crate) fn waiting(&self) -> impl Iterator<Item = LandingId> {
        self.held()
            .map(|l| l.id)
            .filter(|id| self.running.is_none_or(|(running, _)| running != *id))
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

    pub(crate) fn open(&self) -> bool {
        (self.focused || self.confirming_revert()) && self.offers_actions()
    }

    pub(crate) fn first_draw(&mut self) -> bool {
        let Some(id) = self.current().map(|l| l.id) else {
            return false;
        };
        self.opened.insert((id, self.confirming_revert()))
    }

    pub(crate) fn announce(&mut self) -> bool {
        !std::mem::replace(&mut self.announced, true)
    }

    pub(crate) fn draw_failed(&mut self) {
        self.disarm();
        self.announced = false;
    }

    pub(crate) fn shown_above(&self) -> bool {
        self.announced && !self.confirming_revert()
    }

    pub(crate) fn disarm(&mut self) {
        self.drawn = None;
        self.before_draw();
    }

    pub(crate) fn before_draw(&self) {
        self.whole.set(None);
    }

    pub(crate) fn rendered(&self, whole: bool) {
        self.whole.set(Some(whole));
    }

    /// The frame last rendered reached the terminal.
    pub(crate) fn drawn(&mut self) {
        let visible = self.whole.get().filter(|_| self.open());
        if self.drawn.map(|(_, whole)| whole) != visible {
            self.drawn = visible.map(|whole| (Instant::now(), whole));
        }
    }

    /// The editor or an approval took over. Tab must open the card again.
    pub fn clear_focus(&mut self) {
        if self.focused {
            self.focused = false;
            self.disarm();
            self.announced = false;
        }
    }

    pub(crate) fn close_question(&mut self) {
        self.confirm = None;
        self.disarm();
        self.announced = false;
    }

    pub(crate) fn confirming_revert(&self) -> bool {
        self.confirm.is_some()
    }

    /// Either answer can run the queue up to the next hold. An earlier
    /// unsettled landing still blocks everything behind it.
    fn queued(list: &[LandingInfo], id: LandingId) -> impl Iterator<Item = &LandingInfo> {
        list.iter()
            .filter(move |l| {
                l.id != id && !matches!(l.state, LandingState::Landed | LandingState::Reverted)
            })
            .take_while(move |l| l.id > id && l.state == LandingState::Queued)
    }

    /// A running apply or revert replaces the question with a progress row.
    pub(crate) fn offers_actions(&self) -> bool {
        self.running.is_none() && self.current().is_some()
    }

    /// Whether the row takes `key` now: a revert is waiting for its answer, the row is in
    /// front, or the key is the Tab that puts it there, pressed not while the row had just
    /// appeared mid-typing.
    pub fn takes_key(&self, key: &KeyEvent, now: Instant) -> bool {
        let guarded = self
            .guard
            .is_some_and(|t| now.saturating_duration_since(t) < PAUSE);
        self.open() || (key.code == KeyCode::Tab && !guarded && self.offers_actions())
    }

    #[cfg(test)]
    fn on_key(&mut self, key: KeyEvent) -> (bool, Vec<String>) {
        self.on_key_at(key, Instant::now())
    }

    /// Consume premature answers without inserting them in the draft.
    /// Esc can leave a visible card even when it is too small to answer.
    pub(crate) fn on_key_at(&mut self, key: KeyEvent, read: Instant) -> (bool, Vec<String>) {
        let seen = self.drawn.filter(|(at, _)| read >= *at);
        if self.open() && seen.is_none() && matches!(key.code, KeyCode::Esc | KeyCode::Tab) {
            return (true, Vec::new());
        }
        let ready = seen.is_some_and(|(_, whole)| whole);
        if let Some(id) = self.confirm {
            match key.code {
                KeyCode::Char('y' | 'Y') if ready => {
                    self.request = self
                        .current()
                        .filter(|l| l.id == id)
                        .map(|l| (l.clone(), Resolution::Revert));
                    self.close_question();
                }
                KeyCode::Char('n' | 'N') if ready => self.close_question(),
                KeyCode::Esc => self.close_question(),
                _ => {}
            }
            return (true, Vec::new());
        }
        let Some(l) = self.current() else {
            return (false, Vec::new());
        };
        let id = l.id;
        if !self.focused {
            // Tab can reopen a hold after /land before the next poll.
            self.shown = Some(id);
            self.focused = key.code == KeyCode::Tab;
            self.disarm();
            return (self.focused, Vec::new());
        }
        match key.code {
            KeyCode::Char('v' | 'a' | 'r' | 'l') if !ready => return (true, Vec::new()),
            KeyCode::Char('v') => {
                let lines = std::iter::once(l)
                    .chain(Self::queued(&self.list, id))
                    .flat_map(|change| {
                        details(change, true, self.scanner.as_ref(), self.changes(change.id))
                    })
                    .collect();
                return (true, lines);
            }
            KeyCode::Char('a') => self.request = Some((l.clone(), Resolution::Apply)),
            KeyCode::Char('r') => self.confirm = Some(id),
            KeyCode::Char('l') => {
                self.clear_focus();
                self.later.insert(id);
                self.shown = self.current().map(|l| l.id);
                return (
                    true,
                    vec![format!("{id} left held; /land lists it and shows it again")],
                );
            }
            KeyCode::Esc | KeyCode::Tab => {}
            KeyCode::BackTab => return (false, Vec::new()),
            _ => return (true, Vec::new()),
        }
        self.clear_focus();
        (true, Vec::new())
    }

    #[cfg(test)]
    pub(crate) fn ask_revert(&mut self) {
        self.clear_focus();
        self.confirm = self.current().map(|l| l.id);
        self.disarm();
    }

    /// As if the person had not pressed a key for [`PAUSE`] since the row appeared.
    #[cfg(test)]
    pub(crate) fn pause(&mut self) {
        self.guard = None;
    }

    /// The resolve the person asked for, which the chat starts; marked as running.
    pub fn take_shown_request(&mut self) -> Option<(LandingInfo, Resolution)> {
        let (shown, action) = self.request.take()?;
        self.reported = None;
        self.running = Some((shown.id, action));
        Some((shown, action))
    }

    #[cfg(test)]
    pub(crate) fn take_request(&mut self) -> Option<(LandingId, Resolution)> {
        self.take_shown_request().map(|(shown, r)| (shown.id, r))
    }

    pub(crate) fn awaiting_hold(&self, id: LandingId) -> bool {
        self.read_only.is_none()
            && self.running.is_none()
            && self.current().is_none()
            && self
                .list
                .iter()
                .find(|l| l.id == id)
                .is_none_or(|l| l.state == LandingState::Queued)
    }

    /// The revert worker knows which later landings must be reverted
    /// first. Its journal entry can only say there was a conflict.
    pub(crate) fn show_report(
        &mut self,
        id: LandingId,
        what: Reported,
        hold: Option<&HoldReason>,
    ) -> bool {
        if let Some((running, action)) = self.running
            && id == running
        {
            if action == Resolution::Revert && what == Reported::Abandoned {
                return false;
            }
            self.reported = Some(what);
        } else if self.running.is_none()
            && let Some(reason) = hold
            && let Some(l) = self.current()
            && l.id == id
            && matches!(&l.state, LandingState::Held(h) if h == reason)
        {
            // The live reminder gives this exact reason. Keep the outcome
            // of an explicit retry, and holds with no reminder of their own.
            return false;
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
            out.push("Tab to answer: view, apply, revert or later".into());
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
            out.extend(details(l, false, self.scanner.as_ref(), self.changes(l.id)));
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
            let why = shown_reason(reason, scanner);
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
                "↳ {id} reverted in Fusor's private copy. Your folder or branch changed, so Fusor left these files as they are: {}",
                paths(p)
            ),
            RevertOutcome::RestoreFailed {
                error,
                restored,
                unrestored,
                ..
            } => {
                let mut message = format!("↳ {id} reverted in Fusor's private copy.");
                if !restored.is_empty() {
                    message.push_str(&format!(" Fusor restored {}.", paths(restored)));
                }
                message.push_str(&format!(
                    " Fusor could not restore {} ({}).",
                    paths(unrestored),
                    file_error(error, unrestored)
                ));
                message
            }
            RevertOutcome::RevertFirst {
                later,
                paths: files,
                ..
            } => {
                let mut message = format!("↳ {id} not reverted: the changes conflict");
                if !files.is_empty() {
                    message.push_str(&format!(" in {}", paths(files)));
                }
                if !later.is_empty() {
                    let ids = later.iter().map(ToString::to_string).collect::<Vec<_>>();
                    message.push_str(&format!(". Please revert {} first", ids.join(", ")));
                }
                message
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

pub(crate) type DisplayList = (Vec<LandingInfo>, ChatFiles);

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
    pub fn list_for_chat(&self) -> DisplayList {
        self.sup.landings().list_for_chat()
    }

    #[cfg(test)]
    pub fn list(&self) -> Vec<LandingInfo> {
        self.sup.landings().list()
    }

    /// Starts resolving landing `id` as the person asked.
    pub fn start(&mut self, (shown, r): (LandingInfo, Resolution)) {
        let (sup, report) = (self.sup.clone(), Report::new(self.tx.clone(), shown.id, r));
        self.tasks.spawn(async move {
            let out = sup.landings().resolve_shown(&shown, r).await;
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

mod display;
