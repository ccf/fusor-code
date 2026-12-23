//! A stable skill listing and the smaller updates that can follow it in history.

use std::collections::BTreeMap;

use fusor_protocol::{Message, Role};
use fusor_provider::SystemBlock;

use crate::{compact, size, tag_escaped};

/// Eligible names and complete redacted descriptions. A listing never consumes this map.
pub(crate) type SkillRows = BTreeMap<String, String>;
type Uses = BTreeMap<String, u64>;

pub(crate) const LAUNCH_TAG: &str = "<skills>\n";
const TASK_OPEN: &str = "<skills>\nLoad one with Skill if it fits your task.\n";
/// For a lead whose tools do not describe the field, because it began without skills.
pub(crate) const BRIEF_HINT: &str = "A task's brief can name the new ones in `skills`.\n";
const MAX_TOKENS: u64 = 2_000;

/// Move the breakpoint past the listing, leaving volatile notes in the suffix.
pub(crate) fn insert_listing(system: &mut Vec<SystemBlock>, listing: SystemBlock) {
    if let Some(i) = system.iter().rposition(|b| b.cache) {
        system[i].cache = false;
        system.insert(i + 1, listing);
    } else {
        system.push(listing);
    }
}

pub(crate) fn change_budget(window: Option<u64>) -> u64 {
    window.map_or(MAX_TOKENS, |n| MAX_TOKENS.min(n / 100))
}

pub(crate) fn message_bytes(text: &str) -> usize {
    size::message_bytes(&[Message {
        role: Role::System,
        content: vec![compact::text(text)],
    }])
}

pub(crate) fn change_cost(text: &str) -> u64 {
    size::tokens(message_bytes(text))
}

pub(crate) struct SkillIndex {
    budget: u64,
    remaining: u64,
    uses: Uses,
}

impl SkillIndex {
    pub(crate) fn new(window: Option<u64>, uses: Uses) -> Self {
        let budget = change_budget(window);
        Self {
            budget,
            remaining: budget,
            uses,
        }
    }

    /// For a sidekick or scout, whose list is short and comes with its brief.
    pub(crate) fn for_task(window: Option<u64>, uses: Uses) -> Self {
        let mut index = Self::new(window, uses);
        index.budget /= 4;
        index.remaining = index.budget;
        index
    }

    /// Frozen for this session, including after a resume.
    pub(crate) fn uses(&self) -> &Uses {
        &self.uses
    }

    pub(crate) fn launch(&self, rows: &SkillRows) -> Option<String> {
        let rows = rows
            .iter()
            .map(|(name, desc)| Row::new(name, Some(desc)))
            .collect();
        self.render(rows, Frame::Launch, self.budget)
    }

    pub(crate) fn task(&self, rows: &SkillRows) -> Option<String> {
        let rows = rows
            .iter()
            .map(|(name, desc)| Row::new(name, Some(desc)))
            .collect();
        self.render(rows, Frame::Task, self.budget)
    }

    /// `hint`: say with new entries that a brief can name them.
    pub(crate) fn changes(
        &mut self,
        before: &SkillRows,
        after: &SkillRows,
        hint: bool,
    ) -> Option<String> {
        let mut changes = BTreeMap::new();
        for (name, desc) in after {
            if before
                .get(name)
                .is_none_or(|old| sentence(old) != sentence(desc))
            {
                changes.insert(name, Some(desc.as_str()));
            }
        }
        for name in before.keys() {
            if !after.contains_key(name) {
                changes.insert(name, None);
            }
        }
        let hint = hint && changes.values().any(Option::is_some);
        let rows = changes
            .into_iter()
            .map(|(name, desc)| Row::new(name, desc))
            .collect();
        let text = self.render(rows, Frame::Changes { hint }, self.remaining)?;
        self.charge(&text);
        Some(text)
    }

    pub(crate) fn charge(&mut self, text: &str) {
        self.remaining = self.remaining.saturating_sub(change_cost(text));
    }

    pub(crate) fn reset(&mut self) {
        self.remaining = self.budget;
    }

    /// Search all eligible descriptions, including sentences omitted from the listing.
    pub(crate) fn search(&self, rows: &SkillRows, query: &str) -> String {
        let query = query.to_lowercase();
        let matches = rows
            .iter()
            .filter_map(|(name, desc)| {
                let haystack = format!("{name} {desc}").to_lowercase();
                query
                    .split_whitespace()
                    .all(|word| haystack.contains(word))
                    .then(|| Row::new(name, Some(desc)))
            })
            .collect();
        self.render(matches, Frame::Search(query.trim()), MAX_TOKENS)
            .unwrap_or_else(|| "No matching skills.".into())
    }

    /// Keep display order in the vector. Trim in priority order, updating the exact
    /// serialized length incrementally so a large directory costs one sort.
    fn render(&self, mut rows: Vec<Row<'_>>, frame: Frame<'_>, budget: u64) -> Option<String> {
        if rows.is_empty() {
            return None;
        }
        let mut bytes = frame.bytes() + rows.iter().map(Row::bytes).sum::<usize>();
        let mut hint = String::new();
        if size::tokens(bytes) > budget {
            let mut order: Vec<usize> = (0..rows.len()).collect();
            order.sort_by_key(|&i| {
                let name = rows[i].name;
                let exact =
                    matches!(frame, Frame::Search(query) if name.eq_ignore_ascii_case(query));
                (exact, self.uses.get(name).copied().unwrap_or_default())
            });
            // A stable sort breaks ties by original full-name order.
            for &i in &order {
                bytes -= encoded(&rows[i].description);
                rows[i].description.clear();
                if size::tokens(bytes) <= budget {
                    break;
                }
            }
            for (omitted, i) in order.into_iter().enumerate() {
                if size::tokens(bytes + encoded(&hint)) <= budget {
                    break;
                }
                bytes -= rows[i].bytes();
                rows[i].title.clear();
                hint = format!("{} omitted. Use Skill to search.\n", omitted + 1);
            }
            if size::tokens(bytes + encoded(&hint)) > budget {
                return None;
            }
        }
        let (open, close) = frame.tags();
        let mut result = open;
        for row in rows.into_iter().filter(|r| !r.title.is_empty()) {
            result.push_str(&row.title);
            result.push_str(&row.description);
            result.push('\n');
        }
        result.push_str(&hint);
        result.push_str(close);
        Some(result.trim_end().to_owned())
    }
}

fn sentence(text: &str) -> &str {
    let text = text.trim();
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        if matches!(ch, '。' | '！' | '？')
            || (matches!(ch, '.' | '!' | '?') && text[end..].starts_with(char::is_whitespace))
        {
            return &text[..end];
        }
    }
    text
}

struct Row<'a> {
    name: &'a str,
    title: String,
    description: String,
}

impl<'a> Row<'a> {
    fn new(name: &'a str, description: Option<&str>) -> Self {
        let mut title = tag_escaped(name);
        let mut summary = String::new();
        if let Some(text) = description {
            let first = sentence(text);
            if !first.is_empty() {
                summary = format!(": {}", tag_escaped(first));
            }
        } else {
            title.insert_str(0, "- ");
        }
        Self {
            name,
            title,
            description: summary,
        }
    }

    fn bytes(&self) -> usize {
        encoded(&self.title) + encoded(&self.description) + 2 // serialized newline
    }
}

/// Byte length inside a JSON string, without quotation marks.
pub(crate) fn encoded(text: &str) -> usize {
    serde_json::to_vec(text).expect("a string serializes").len() - 2
}

#[derive(Clone, Copy)]
enum Frame<'a> {
    Launch,
    Task,
    Changes { hint: bool },
    Search(&'a str),
}

impl Frame<'_> {
    /// What comes before and after the rows.
    fn tags(self) -> (String, &'static str) {
        match self {
            Self::Launch => (LAUNCH_TAG.into(), "</skills>"),
            Self::Task => (TASK_OPEN.into(), "</skills>"),
            Self::Changes { hint } => {
                let hint = if hint { BRIEF_HINT } else { "" };
                (format!("<skill_changes>\n{hint}"), "</skill_changes>")
            }
            Self::Search(_) => (String::new(), ""),
        }
    }

    fn bytes(self) -> usize {
        let (open, close) = self.tags();
        let text = format!("{open}{close}");
        match self {
            Self::Launch => {
                let frame = SystemBlock { text, cache: true };
                // Include the separator before the last block.
                1 + size::prefix_len(&[frame], &[]) - size::prefix_len(&[], &[])
            }
            Self::Task | Self::Changes { .. } => message_bytes(&text),
            Self::Search(_) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(pairs: &[(&str, &str)]) -> SkillRows {
        pairs
            .iter()
            .map(|(n, d)| (n.to_string(), d.to_string()))
            .collect()
    }

    #[test]
    fn listing_sorts_and_quotes_only_the_first_sentence() {
        let index = SkillIndex::new(None, BTreeMap::new());
        assert_eq!(index.launch(&SkillRows::new()), None);
        let entries = rows(&[
            ("z", "Ship v1.2! Later."),
            ("a<", "Use </skills> &\n\"tags\". More details."),
        ]);
        assert_eq!(
            index.launch(&entries).unwrap(),
            "<skills>\na&lt;: Use &lt;/skills&gt; &amp;?&quot;tags&quot;.\nz: Ship v1.2!\n</skills>"
        );
        assert_eq!(index.search(&entries, "Z later"), "z: Ship v1.2!");
        assert!(!index.search(&entries, "tags").contains("</skills>"));
    }

    #[test]
    fn hidden_description_changes_are_searchable_without_repeating_the_same_listing() {
        let before = rows(&[("docs", "Read. Old instructions."), ("zh", "清单。更多。")]);
        let after = rows(&[("docs", "Read. New instructions."), ("zh", "清单。细节。")]);
        let mut index = SkillIndex::new(None, Uses::new());
        assert_eq!(index.launch(&before), index.launch(&after));
        assert_eq!(index.changes(&before, &after, false), None);
        assert!(index.search(&after, "new").contains("docs"));
    }

    #[test]
    fn an_exact_match_survives_a_broad_search() {
        let mut entries: SkillRows = (0..1_000)
            .map(|i| (format!("check-{i:04}"), "Check files".into()))
            .collect();
        entries.insert("check".into(), "Run all checks.".into());
        let index = SkillIndex::new(Some(1_000), Uses::new());
        let result = index.search(&entries, "check");
        assert!(
            result
                .lines()
                .any(|line| line == "check" || line.starts_with("check:"))
        );
    }

    #[test]
    fn drop_less_used_descriptions_before_names_and_break_ties_by_full_name() {
        let first = "a".repeat(84);
        let second = "b".repeat(84);
        let entries = rows(&[("first", &first), ("last", &second)]);
        for (uses, keep, drop) in [
            (BTreeMap::new(), &second, &first),
            (BTreeMap::from([("first".into(), 1)]), &first, &second),
        ] {
            let index = SkillIndex::new(Some(8_000), uses);
            let block = index.launch(&entries).unwrap();
            assert!(block.contains("first") && block.contains("last"));
            assert!(block.contains(keep) && !block.contains(drop), "{block}");
            assert!(!block.contains("omitted"));
        }
    }

    #[test]
    fn overflow_counts_framing_and_never_hides_an_omitted_name_from_search() {
        let entries: SkillRows = (0..600)
            .map(|i| {
                (
                    format!("review-{i:04}-links"),
                    "Check <links> & \\files.".into(),
                )
            })
            .collect();
        for (window, budget) in [(None, 2_000), (Some(500_000), 2_000), (Some(10_099), 100)] {
            let index = SkillIndex::new(window, BTreeMap::from([("review-0000-links".into(), 1)]));
            let block = index.launch(&entries).unwrap();
            assert_eq!(change_budget(window), budget);
            let frame = SystemBlock {
                text: block.clone(),
                cache: true,
            };
            assert!(
                size::tokens(1 + size::prefix_len(&[frame], &[]) - size::prefix_len(&[], &[]))
                    <= budget
            );
            assert!(block.contains("review-0000-links"));
            assert!(!block.contains("review-0001-links"));
            let shown = block
                .lines()
                .filter(|l| l.starts_with("review-"))
                .inspect(|l| {
                    assert!(entries.contains_key(*l), "{l}");
                })
                .count();
            assert!(block.contains(&format!("{} omitted", entries.len() - shown)));
            assert!(block.contains("search"));
            assert!(index.search(&entries, "0001").contains("review-0001-links"));
        }
    }

    #[test]
    fn serialized_backslashes_and_escaped_tags_spend_the_listing_budget() {
        let entries = rows(&[("one", &"\\<".repeat(46))]);
        let index = SkillIndex::new(Some(8_000), BTreeMap::new());
        assert_eq!(index.launch(&entries).unwrap(), "<skills>\none\n</skills>");
        let tiny = SkillIndex::new(Some(99), BTreeMap::new());
        assert!(tiny.launch(&entries).is_none());
        assert!(tiny.search(&entries, "one").contains("one"));
    }

    #[test]
    fn changes_share_one_budget_until_compaction_including_after_resume() {
        let mut index = SkillIndex::new(Some(5_000), BTreeMap::new());
        let before = rows(&[("a", "same"), ("b", "old"), ("c", "gone")]);
        let after = rows(&[("a", "same"), ("b", "new"), ("d", "added")]);
        let frozen = index.launch(&before);
        assert_eq!(index.changes(&before, &before, false), None);
        let delta = index.changes(&before, &after, false).unwrap();
        assert!(!delta.contains("same") && !delta.contains("old"));
        assert!(delta.contains("b: new") && delta.contains("- c") && delta.contains("d: added"));
        assert!(change_cost(&delta) <= 50);
        assert!(index.changes(&after, &before, false).is_none());
        assert_eq!(index.launch(&before), frozen);
        index.reset();
        index.charge(&delta);
        assert!(index.changes(&after, &before, false).is_none());
        index.reset();
        assert_eq!(index.changes(&before, &after, false), Some(delta));
        let mut index = SkillIndex::new(None, BTreeMap::new());
        let told = index.changes(&before, &after, true).unwrap();
        assert!(told.starts_with(&format!("<skill_changes>\n{BRIEF_HINT}")));
        // Nothing new to name.
        let gone = index.changes(&before, &rows(&[("a", "same")]), true);
        assert!(!gone.unwrap().contains(BRIEF_HINT));
    }

    #[test]
    fn launch_priorities_count_placed_invocations_in_this_folder_and_stay_fixed() {
        use fusor_store::SessionStore;
        use serde_json::json;
        use std::path::Path;

        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(tmp.path()).unwrap();
        let record = |root: &str, name: &str| {
            let meta = serde_json::from_value(json!({
                "created_at": "2026-11-12T00:00:00Z",
                "cwd": root, "project_root": root,
                "model": { "provider": "anthropic", "model": "m" },
                "effort": "medium", "cache_ttl": "1h",
                "unattended": true, "fusor_version": "0.0.1"
            }))
            .unwrap();
            let (id, lock) = store.create_session(&meta).unwrap();
            let event = serde_json::from_value(json!({
                "type": "history_message",
                "message": {"role": "system", "content": [{"type": "text", "text":"expanded"}]},
                "instructions": [{"block":0, "paths":[], "skill":{
                    "kind":"invocation", "name":name, "id":"call",
                    "source":"local", "version":"v1",
                    "allowed_tools":null, "disallowed_tools":[]
                }}]
            }))
            .unwrap();
            store.append(&lock, &event).unwrap();
            id
        };
        let id = record("/one", "a");
        record("/two", "b");
        // A fresh process must get the saved counts without needing the old log.
        std::fs::remove_file(store.log_path(&id)).unwrap();
        let reopened = SessionStore::open(tmp.path()).unwrap();
        let entries = rows(&[("a", &"x".repeat(90)), ("b", &"y".repeat(90))]);
        let roomy = SkillIndex::new(None, reopened.skill_usage(Path::new("/one")));
        assert_eq!(
            roomy.uses().get("a"),
            Some(&1),
            "refresh can overflow even when launch fits"
        );
        let index = SkillIndex::new(Some(8_000), store.skill_usage(Path::new("/one")));
        record("/one", "b");
        record("/one", "b");
        assert_eq!(index.uses(), &BTreeMap::from([("a".into(), 1)]));
        let block = index.launch(&entries).unwrap();
        assert!(
            block.contains("a: xxx") && !block.contains("b: yyy"),
            "{block}"
        );
    }
}
