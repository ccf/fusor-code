//! Saved redacted skill text. A compaction changes positions, never the original
//! invocation, its restrictions or the text available for retrieval.

use fusor_protocol::{ContentBlock, SkillPlacement};

use crate::compact::text;
use crate::skill_index::{SkillIndex, change_budget, change_cost};
use crate::tag_escaped;

#[derive(Default)]
pub(crate) struct SkillHistory {
    entries: Vec<Entry>,
    since_compaction: usize,
}

struct Entry {
    at: usize,
    placement: SkillPlacement,
    body: String,
}

impl SkillHistory {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn placements(&self) -> impl DoubleEndedIterator<Item = &SkillPlacement> {
        self.entries.iter().map(|entry| &entry.placement)
    }

    /// The listing changes the lead was sent, oldest first.
    pub(crate) fn changes(&self) -> impl Iterator<Item = &str> {
        let changes = self.entries.iter();
        let changes = changes.filter(|e| e.placement == SkillPlacement::Changes);
        changes.map(|e| e.body.as_str())
    }

    pub(crate) fn record(&mut self, at: usize, placement: SkillPlacement, body: String) {
        self.entries.push(Entry {
            at,
            placement,
            body,
        });
    }

    pub(crate) fn get(&self, id: &str) -> Option<(&SkillPlacement, &str)> {
        self.entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.placement {
                SkillPlacement::Invocation { id: saved, .. } if saved == id => {
                    Some((&entry.placement, entry.body.as_str()))
                }
                _ => None,
            })
    }

    /// Called only after a replacement commits, in both live history and replay.
    pub(crate) fn replace(&mut self, cut: usize) {
        self.since_compaction = self.entries.len();
        for entry in &mut self.entries {
            entry.at = if entry.at < cut {
                0
            } else {
                entry.at - cut + 1
            };
        }
    }

    pub(crate) fn charge_changes(&self, index: &mut SkillIndex) {
        for entry in &self.entries[self.since_compaction..] {
            if entry.placement == SkillPlacement::Changes {
                index.charge(&entry.body);
            }
        }
    }

    /// Reattach a contiguous suffix of changes in chronological order. Omitting
    /// a later change but keeping an earlier one could resurrect a removed row.
    pub(crate) fn restore(&self, cut: usize, window: Option<u64>) -> Vec<ContentBlock> {
        use crate::size::tokens;
        use crate::skill_index::{encoded, message_bytes};

        let lost = self.entries.iter().rev().filter(|entry| entry.at < cut);
        let mut remaining = change_budget(window);
        let mut blocks = Vec::new();
        for entry in lost
            .clone()
            .filter(|e| e.placement == SkillPlacement::Changes)
        {
            let Some(left) = remaining.checked_sub(change_cost(&entry.body)) else {
                break;
            };
            remaining = left;
            blocks.push(text(&entry.body));
        }
        blocks.reverse();

        // Reserve a single block of references before fitting whole bodies. Count
        // one encoded newline per row and remove the last one from the framing.
        let budget = window.map_or(4_000, |n| 4_000.min(n / 50));
        let newline = encoded("\n");
        let frame = message_bytes("") - newline;
        let fits = |body_tokens, row_bytes| body_tokens + tokens(frame + row_bytes) <= budget;
        let (mut body_tokens, mut row_bytes, mut all_bodies) = (0, 0, 0);
        let mut saved = Vec::new();
        for entry in lost {
            let SkillPlacement::Invocation { name, id, .. } = &entry.placement else {
                continue;
            };
            let reference = format!("Saved skill {} ({})", tag_escaped(name), tag_escaped(id));
            let body_cost = change_cost(&entry.body);
            let bytes = encoded(&reference) + newline;
            // A tiny body may cost less than even one row. Keeping every body
            // also avoids the reference block's framing entirely.
            let (reserve, row) = if body_cost < tokens(bytes) {
                (body_cost, 0)
            } else {
                (0, bytes)
            };
            if all_bodies + body_cost > budget && !fits(body_tokens + reserve, row_bytes + row) {
                break;
            }
            all_bodies += body_cost;
            body_tokens += reserve;
            row_bytes += row;
            saved.push((&entry.body, body_cost - reserve, reference, row));
        }
        let mut omitted = Vec::new();
        for (body, extra, reference, row) in saved {
            if all_bodies <= budget || fits(body_tokens + extra, row_bytes - row) {
                body_tokens += extra;
                row_bytes -= row;
                blocks.push(text(body));
            } else {
                omitted.push(reference);
            }
        }
        if !omitted.is_empty() {
            blocks.push(text(&omitted.join("\n")));
        }
        blocks
    }
}
