//! Result events for the lead (Rulings 59 and 89).
//!
//! An event is a `<fusor_event>` header holding only runtime-generated values (state, status,
//! check outcomes, flag kinds and counts), then one untrusted-data envelope per item: each
//! report field, the paths with the diffstat and flag details, then the hunks. Each envelope
//! draws its nonce when the event is built, after the report and gates are final. An item
//! over its own limit, or one that would take the event over the page cap, is stored whole as
//! a labelled blob and replaced by a trusted pointer line, which the lead reads through the
//! labelled `ReadStored`. An item that cannot be wrapped is withheld.

use fusor_protocol::BlobRef;
use fusor_protocol::journal::{HoldReason, NotLanded};
use fusor_protocol::task::{
    CheckOutcome, Finding, Flag, ReviewPacket, SidekickReport, TaskId, TaskState,
};
use fusor_tools::envelope::{Nonces, untrusted, withheld_notice};

/// Characters each report field but `notes` may hold inline (Ruling 89).
pub const FIELD_CHARS: usize = 4_000;

/// Characters the paths and diffstat may hold inline, together (Ruling 89).
pub const PATHS_CHARS: usize = 8_000;

/// Characters kept free for each item still to come, so its pointer line always fits.
const POINTER_RESERVE: usize = 400;

/// One item of an event, before it is wrapped.
pub struct Item {
    /// The envelope's `source` and the blob's label: `report`, `findings`, `diff`,
    /// `process` or `paths`.
    pub source: &'static str,
    /// What the item is, for the envelope's `field` attribute and the pointer line.
    pub field: &'static str,
    pub body: String,
    /// The most characters it may hold inline.
    pub limit: usize,
}

pub(crate) fn critic_item(body: String) -> Item {
    Item {
        source: "critic-feedback",
        field: "findings",
        body,
        limit: PATHS_CHARS,
    }
}

/// Stores an item's body as a blob labelled with its source, for the lead's `ReadStored`.
pub trait BlobSink {
    fn store(&self, body: &str, source: &str) -> Option<BlobRef>;

    /// Stores runtime text (no sidekick text) as a plain blob, which `ReadStored` returns as
    /// it is.
    fn store_plain(&self, _body: &str) -> Option<BlobRef> {
        None
    }
}

/// The header line and items as one event of at most `cap` characters, given that `header`
/// itself is short. Empty items are left out.
pub fn build(
    header: &str,
    task: TaskId,
    items: Vec<Item>,
    nonces: &Nonces,
    cap: usize,
    sink: &dyn BlobSink,
) -> String {
    let task = task.to_string();
    build_with(header, &[("task", &task)], items, nonces, cap, sink)
}

/// [`build`] with `attrs` on each envelope in place of the task, then the item's `field`: a
/// landing's events name the landing (Task 18).
pub fn build_with(
    header: &str,
    attrs: &[(&str, &str)],
    items: Vec<Item>,
    nonces: &Nonces,
    cap: usize,
    sink: &dyn BlobSink,
) -> String {
    let items: Vec<Item> = items.into_iter().filter(|i| !i.body.is_empty()).collect();
    let count = items.len();
    // The header holds runtime text only, but it grows with the checks and gate logs: past
    // its share it is stored whole as a plain blob, and the event keeps its opening tag and
    // a pointer, so every item's pointer still fits under the cap (Greptile review).
    let budget = cap.saturating_sub(count * (POINTER_RESERVE + 1));
    let mut out = bound_header(header, budget, sink);
    for (i, item) in items.into_iter().enumerate() {
        let reserve = (count - i - 1) * POINTER_RESERVE;
        let chars = item.body.chars().count();
        let room = cap.saturating_sub(out.chars().count() + reserve + 1);
        let piece = if chars > item.limit {
            pointer(&item, chars, sink)
        } else {
            let mut all: Vec<(&str, &str)> = attrs.to_vec();
            all.push(("field", item.field));
            match untrusted(nonces, item.source, &all, &item.body) {
                Ok(w) if w.text.chars().count() <= room => w.text,
                Ok(_) => pointer(&item, chars, sink),
                Err(e) if e.withheld() => withheld_notice(item.source),
                Err(e) => {
                    tracing::error!(error = %e, "wrapping a result item failed; withheld");
                    withheld_notice(item.source)
                }
            }
        };
        out.push('\n');
        out.push_str(&piece);
    }
    out
}

/// `header` if it fits in `budget` characters; otherwise its opening line, a pointer to the
/// whole header stored as a plain blob, and its closing tag (or, if it cannot be stored, as
/// much of it as fits).
fn bound_header(header: &str, budget: usize, sink: &dyn BlobSink) -> String {
    let chars = header.chars().count();
    if chars <= budget {
        return header.to_owned();
    }
    let open = header.lines().next().unwrap_or("<fusor_event>");
    let close = "</fusor_event>";
    let note = match sink.store_plain(header) {
        Some(r) => format!(
            "[fusor: this result's details ({chars} characters: checks, flags, counts and gate \
             logs) are stored at {r}; read them with ReadStored]"
        ),
        None => "[fusor: this result's details were too long to show]".to_owned(),
    };
    let short = format!("{open}\n{note}\n{close}");
    if short.chars().count() <= budget {
        return short;
    }
    // A cap too small even for that: the opening line, cut, and the closing tag.
    let keep = budget.saturating_sub(close.len() + 1);
    let cut: String = open.chars().take(keep).collect();
    format!("{cut}\n{close}")
}

/// The trusted line naming the blob that holds `item` whole, or the withheld notice if it
/// could not be stored.
fn pointer(item: &Item, chars: usize, sink: &dyn BlobSink) -> String {
    match sink.store(&item.body, item.source) {
        Some(r) => format!(
            "[fusor: the {} ({chars} characters) is stored whole at {r}, labelled {}. Read it \
             with ReadStored, which returns it one page at a time inside an untrusted-data \
             envelope]",
            item.field, item.source
        ),
        None => withheld_notice(item.source),
    }
}

/// A state's name as the journal writes it.
pub fn state_name(s: TaskState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{s:?}"))
}

/// Why a landing is held, in a few words. Paths are quoted, since a sidekick chose them.
pub fn hold_reason(h: &HoldReason) -> String {
    match h {
        HoldReason::Flagged(flags) => {
            let f: Vec<String> = flags.iter().map(flag_text).collect();
            format!("flagged: {}", f.join(", "))
        }
        HoldReason::GateOverride => "a gate failure was overridden".into(),
        HoldReason::TreeMoved { paths, .. } => format!("the tree changed under it at {paths:?}"),
        HoldReason::WriteFailed { error, .. } => format!("a write failed: {error}"),
        HoldReason::SnapshotFailed { reason } => format!("its snapshot failed: {reason}"),
        HoldReason::BranchChanged { .. } => "the branch changed".into(),
        HoldReason::Requested => "--land hold".into(),
        HoldReason::Reconciled {
            not_landed: why, ..
        } => format!("finished by reconcile; {}", not_landed(*why)),
    }
}

/// Why a run did not land what it merged.
pub fn not_landed(why: Option<NotLanded>) -> &'static str {
    match why {
        Some(NotLanded::FinalGatesFailed) => "its run's final gates failed",
        Some(NotLanded::FinalRefused) => "its run's final landing was refused",
        Some(NotLanded::Interrupted) => "its run was interrupted",
        None => "its run ended before landing it",
    }
}

/// A flag's kind, and its path when it has one.
fn flag_text(f: &Flag) -> String {
    let v = serde_json::to_value(f).unwrap_or_default();
    let kind = v["kind"].as_str().unwrap_or("flag").to_owned();
    match v.get("path").and_then(serde_json::Value::as_str) {
        Some(p) => format!("{kind} {p:?}"),
        None => kind,
    }
}

/// A flag's kind, which is runtime-generated, as the journal writes it.
pub fn flag_kind(f: &Flag) -> String {
    serde_json::to_value(f)
        .ok()
        .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

/// `ok`-style names of check outcomes in gate-set order, and their counts.
pub fn checks_line(
    order: &[String],
    checks: &std::collections::BTreeMap<String, CheckOutcome>,
) -> String {
    if order.is_empty() {
        return "checks: none".into();
    }
    let names: Vec<String> = order
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let o = checks
                .get(c)
                .and_then(|o| serde_json::to_value(o).ok())
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "not_run".into());
            format!("{}={o}", i + 1)
        })
        .collect();
    format!(
        "checks (acceptance commands by number): {}",
        names.join(" ")
    )
}

/// Flag kinds with counts, in first-raised order.
pub fn flags_line(flags: &[Flag]) -> String {
    let mut kinds: Vec<(String, usize)> = Vec::new();
    for f in flags {
        let k = flag_kind(f);
        match kinds.iter_mut().find(|(n, _)| *n == k) {
            Some((_, c)) => *c += 1,
            None => kinds.push((k, 1)),
        }
    }
    if kinds.is_empty() {
        return "flags: none".into();
    }
    let parts: Vec<String> = kinds.iter().map(|(k, c)| format!("{k} x{c}")).collect();
    format!("flags: {}", parts.join(", "))
}

/// The report's fields as items, in Ruling 89's order. The findings are two items: those
/// whose quote is within [`FIELD_CHARS`], then those whose quote is over it, which always go
/// whole to a blob labelled `findings` behind a trusted pointer (Ruling 89). A Query's
/// findings, checked at its base, are bounded inline by the page cap only; an Edit's,
/// unchecked, by [`FIELD_CHARS`] like any other report field.
pub fn report_items(r: &SidekickReport, notes_limit: usize, query: bool) -> Vec<Item> {
    let (short, long): (Vec<&Finding>, Vec<&Finding>) = r
        .findings
        .iter()
        .partition(|f| f.quote.chars().count() <= FIELD_CHARS);
    vec![
        Item {
            source: "report",
            field: "notes",
            body: r.notes.clone(),
            limit: notes_limit,
        },
        Item {
            source: "report",
            field: "open_questions",
            body: r
                .open_questions
                .iter()
                .map(|q| format!("- {q}\n"))
                .collect(),
            limit: FIELD_CHARS,
        },
        Item {
            source: "findings",
            field: "findings",
            body: findings_text(&short),
            limit: if query { usize::MAX } else { FIELD_CHARS },
        },
        Item {
            source: "findings",
            field: "long_quote_findings",
            body: findings_text(&long),
            limit: FIELD_CHARS,
        },
    ]
}

fn findings_text(f: &[&Finding]) -> String {
    f.iter()
        .map(|x| {
            format!(
                "{}:{}-{}\n{}\n",
                x.path.display(),
                x.start_line,
                x.end_line,
                x.quote
            )
        })
        .collect()
}

/// The paths with their diffstat and the flag details, then the hunks, as items.
pub fn diff_items(packet: &ReviewPacket, flags: &[Flag], hunk_chars: usize) -> Vec<Item> {
    let mut paths = String::new();
    for d in &packet.diffstat {
        let kind = serde_json::to_value(d.change)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        paths.push_str(&format!(
            "{kind} +{} -{} {}\n",
            d.added,
            d.removed,
            d.path.display()
        ));
    }
    for o in &packet.omitted {
        match &o.reason {
            Some(kind) => paths.push_str(&format!(
                "withheld from the packet and ReadDiff, flagged {kind} ({} lines): {}\n",
                o.lines,
                o.path.display()
            )),
            None => paths.push_str(&format!(
                "omitted from the packet ({} lines): {}\n",
                o.lines,
                o.path.display()
            )),
        }
    }
    for f in flags {
        if let Ok(s) = serde_json::to_string(f) {
            paths.push_str(&format!("flag {s}\n"));
        }
    }
    let hunks: String = packet
        .hunks
        .iter()
        .map(|h| format!("--- {}\n{}\n{}", h.path.display(), h.header, h.text))
        .collect();
    vec![
        Item {
            source: "diff",
            field: "paths",
            body: paths,
            limit: PATHS_CHARS,
        },
        Item {
            source: "diff",
            field: "hunks",
            body: hunks,
            limit: hunk_chars.max(1),
        },
    ]
}
