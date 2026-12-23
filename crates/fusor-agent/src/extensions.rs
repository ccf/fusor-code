//! The skills and commands of a running session, shared with the chat. The chat lists and
//! switches them while the lead works, and nothing it does here changes the cached prefix.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use fusor_config::ReadFs;
pub use fusor_config::Scope;
pub use fusor_config::skills::{Kind, RESERVED, State};
use fusor_config::skills::{Skill, SkillCatalog};
use fusor_secrets::Scanner;

use crate::SharedSkills;
use crate::skill_grants;
use crate::skill_index::BRIEF_HINT;

/// Text shown on one line has no use for more.
const MAX_SHOWN: usize = 300;

/// Something the person can run by typing its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typable {
    pub name: String,
    pub hint: Option<String>,
    pub description: String,
}

/// Who can use an entry, and how the lead learns of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Listed,
    /// Left out of the lead's list for space. A search finds it.
    Search,
    /// Found by a refresh. The lead is told with the next message.
    Next,
    PersonOnly,
    LeadOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub name: String,
    pub description: String,
    /// What its `allowed-tools` lets it do, and what of it Fusor ignored. For an entry
    /// that is on.
    pub tools: String,
    pub source: String,
    /// `None` for a file or folder that was skipped before its name counted.
    pub scope: Option<Scope>,
    pub state: State,
    /// For an entry that is on.
    pub reach: Option<Reach>,
}

/// Redacted, single-line text, made when the catalog changes and never on a key press.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct View {
    pub typable: Vec<Typable>,
    pub entries: Vec<Entry>,
}

/// What the lead has been told about.
#[derive(Default)]
pub(crate) struct Told {
    /// Every name it can use as of its last message.
    pub known: BTreeSet<String>,
    /// Those that fit in its list or in a later change to it.
    pub shown: BTreeSet<String>,
}

impl Told {
    /// Read the names from a listing, or from a change to one, which marks removals.
    pub fn read(&mut self, block: &str) {
        for line in block.lines() {
            if line.starts_with('<')
                || line.ends_with("Use Skill to search.")
                || line == BRIEF_HINT.trim_end()
            {
                continue;
            }
            if let Some(gone) = line.strip_prefix("- ") {
                self.shown.remove(gone);
            } else {
                let name = line.split_once(": ").map_or(line, |(name, _)| name);
                self.shown.insert(name.to_owned());
            }
        }
    }
}

struct Shared {
    catalog: SharedSkills,
    told: Mutex<Told>,
    view: Mutex<Arc<View>>,
    /// The lead has to be told of a change at its next message.
    changed: AtomicBool,
    fs: Arc<dyn ReadFs + Send + Sync>,
    scanner: Arc<Scanner>,
}

/// A handle for the person's chat. Copies share one catalog with the session.
#[derive(Clone)]
pub struct Extensions(Arc<Shared>);

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A name must remain addressable exactly as listed. Withhold names and security
/// metadata that cannot be recorded unchanged.
pub(crate) fn safe(skill: &Skill, scanner: &Scanner) -> bool {
    scanner.scan(&skill.name).is_empty()
        && scanner.scan(&skill.source.to_string_lossy()).is_empty()
        && skill
            .allowed_tools
            .iter()
            .chain(&skill.disallowed_tools)
            .all(|s| scanner.scan(s).is_empty())
}

/// The name and the arguments of a message that starts with a command, `/name args`.
/// A path or other text after the slash names none.
pub fn typed_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.');
    (!name.is_empty() && name.bytes().all(plain)).then(|| (name, args.trim()))
}

impl Extensions {
    pub(crate) fn new(
        catalog: SharedSkills,
        fs: Arc<dyn ReadFs + Send + Sync>,
        scanner: Arc<Scanner>,
    ) -> Self {
        Self(Arc::new(Shared {
            catalog,
            told: Mutex::default(),
            view: Mutex::default(),
            changed: AtomicBool::new(false),
            fs,
            scanner,
        }))
    }

    pub(crate) fn catalog(&self) -> MutexGuard<'_, SkillCatalog> {
        self.0.catalog.catalog()
    }

    pub(crate) fn in_briefs(&self) -> bool {
        self.0.catalog.in_briefs()
    }

    /// What the catalog's files are read through.
    pub(crate) fn fs(&self) -> Arc<dyn ReadFs + Send + Sync> {
        self.0.fs.clone()
    }

    pub(crate) fn take_changed(&self) -> bool {
        self.0.changed.swap(false, Ordering::Acquire)
    }

    pub(crate) fn tell(&self, update: impl FnOnce(&mut Told)) {
        update(&mut guard(&self.0.told));
        self.rebuild();
    }

    /// What is available now. Cheap enough for every frame.
    pub fn view(&self) -> Arc<View> {
        guard(&self.0.view).clone()
    }

    /// Read every known folder again. Changed bodies need none of this: they are read on
    /// use.
    pub fn refresh(&self) {
        self.catalog().refresh(self.0.fs.as_ref());
        self.0.changed.store(true, Ordering::Release);
        self.rebuild();
    }

    /// Take up a personal switch that was just saved.
    pub fn switched(&self) {
        self.catalog().apply_switches(self.0.fs.as_ref());
        self.0.changed.store(true, Ordering::Release);
        self.rebuild();
    }

    /// Why a typed name cannot run, `None` when it can or when nothing has that name.
    pub fn why_not(&self, name: &str) -> Option<String> {
        let why = self.catalog().typed(name)?.err()?;
        Some(self.shown(&why))
    }

    fn shown(&self, text: &str) -> String {
        // Scan the whole text, so that no cut or joined line can hide a secret.
        let text = self.0.scanner.redact(text).text;
        let mut line = String::new();
        for word in text.split_whitespace() {
            if !line.is_empty() {
                line.push(' ');
            }
            line.extend(word.chars().filter(|c| !c.is_control()));
        }
        line.chars().take(MAX_SHOWN).collect()
    }

    fn rebuild(&self) {
        let catalog = self.catalog();
        let told = guard(&self.0.told);
        let path = |p: &Path| self.shown(&p.to_string_lossy());
        let root = &catalog.paths().project_root;
        let reach = |s: &Skill| match (s.model_invocable, s.user_invocable) {
            (false, _) => Reach::PersonOnly,
            (_, false) => Reach::LeadOnly,
            _ if told.shown.contains(&s.name) => Reach::Listed,
            _ if told.known.contains(&s.name) => Reach::Search,
            _ => Reach::Next,
        };
        let typable = catalog
            .typable()
            .filter(|s| safe(s, &self.0.scanner))
            .map(|s| Typable {
                name: s.name.clone(),
                hint: s.argument_hint.as_deref().map(|h| self.shown(h)),
                description: self.shown(&s.description),
            })
            .collect();
        let entries = catalog
            .listing()
            .into_iter()
            .map(|l| {
                let skill = l.skill.filter(|_| l.state == State::On);
                Entry {
                    kind: l.kind,
                    name: self.shown(&l.name),
                    description: skill.map_or_else(String::new, |s| self.shown(&s.description)),
                    tools: skill
                        .map_or_else(String::new, |s| self.shown(&skill_grants::about(s, root))),
                    source: path(&l.source),
                    scope: l.scope,
                    state: match l.state {
                        State::Skipped(why) => State::Skipped(self.shown(&why)),
                        State::Overridden(by) => State::Overridden(path(&by).into()),
                        state => state,
                    },
                    reach: skill.map(reach),
                }
            })
            .collect();
        *guard(&self.0.view) = Arc::new(View { typable, entries });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_name_after_the_slash_is_a_command() {
        for (text, expected) in [
            ("/release Friday  noon ", Some(("release", "Friday  noon"))),
            ("/review:links", Some(("review:links", ""))),
            ("/plan.review\nmore", Some(("plan.review", "more"))),
            ("/usr/bin/env is missing", None),
            ("/ alone", None),
            ("/", None),
            ("/*.rs", None),
            (" /release", None),
            ("release", None),
        ] {
            assert_eq!(typed_command(text), expected, "{text}");
        }
    }

    #[test]
    fn told_names_follow_a_listing_and_its_changes() {
        let mut told = Told::default();
        told.read("<skills>\na: First.\nreview:links: Check.\nz\n2 omitted. Use Skill to search.\n</skills>");
        told.read(&format!(
            "<skill_changes>\n{BRIEF_HINT}- a\nnew: Just now.\n</skill_changes>"
        ));
        let shown: Vec<_> = told.shown.iter().map(String::as_str).collect();
        assert_eq!(shown, ["new", "review:links", "z"]);
    }
}
