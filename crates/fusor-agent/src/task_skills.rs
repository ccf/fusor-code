//! The skills and commands that one attempt at a task can use. It has its own catalog, so
//! nothing it loads or restricts reaches another task or the lead.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use fusor_config::skills::{Skill, SkillCatalog, TaskView};
use fusor_config::{ConfigPaths, ReadFs};
use fusor_policy::{Policy, ToolCall, evaluate};
use fusor_protocol::Decision;
use serde_json::json;

use crate::skill_template::has_command;

/// The catalog that a lead's session, its chat and its tasks share.
#[derive(Clone)]
pub struct SharedSkills {
    catalog: Arc<Mutex<SkillCatalog>>,
    /// Whether the lead's tools describe a brief's `skills`, once that is decided.
    in_briefs: Arc<Mutex<Option<bool>>>,
}

impl From<SkillCatalog> for SharedSkills {
    fn from(catalog: SkillCatalog) -> Self {
        Self {
            catalog: Arc::new(Mutex::new(catalog)),
            in_briefs: Arc::default(),
        }
    }
}

impl SharedSkills {
    pub fn catalog(&self) -> MutexGuard<'_, SkillCatalog> {
        self.catalog.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the lead's tools describe a brief's `skills`. They are part of the cached
    /// prefix, so the first answer holds for the session, whatever becomes of its skills.
    pub fn in_briefs(&self) -> bool {
        let mut decided = self.in_briefs.lock().unwrap_or_else(|e| e.into_inner());
        *decided.get_or_insert_with(|| self.catalog().has_model_skills())
    }

    /// Keep what the requests of a resumed session had.
    pub(crate) fn keep_in_briefs(&self, had: bool) {
        *self.in_briefs.lock().unwrap_or_else(|e| e.into_inner()) = Some(had);
    }
}

/// Where a task works and what its brief says.
pub struct TaskPlace<'a> {
    pub names: &'a [String],
    pub files: &'a [PathBuf],
    /// The session's paths with the task's folder and project.
    pub paths: ConfigPaths,
    /// Reads the project as the task sees it, and everything else in place.
    pub fs: Arc<dyn ReadFs + Send + Sync>,
    pub policy: Policy,
    /// It only answers a question, so no command of a skill runs.
    pub text_only: bool,
}

#[derive(Clone)]
pub struct TaskSkills {
    pub(crate) catalog: SkillCatalog,
    pub(crate) fs: Arc<dyn ReadFs + Send + Sync>,
    pub(crate) named: Vec<String>,
    pub(crate) text_only: bool,
}

impl TaskSkills {
    /// Read the headers for a task, and say why each name it cannot use is refused.
    pub fn find(session: &SharedSkills, place: TaskPlace) -> (Self, Vec<(String, String)>) {
        // The headers are read outside the lock, which the chat takes while it draws.
        let catalog = session.catalog().clone();
        let cwd = place.paths.cwd.clone();
        let policy = place.policy;
        let view = TaskView {
            paths: place.paths,
            can_read: Arc::new(move |path| {
                let input = json!({"file_path":path});
                let call = ToolCall {
                    tool: "Read",
                    input: &input,
                    cwd: &cwd,
                };
                evaluate(&reads(&policy, path), &call) == Decision::Allow
            }),
            names: place.names,
            files: place.files,
        };
        let (mut catalog, mut refused) = catalog.for_task(place.fs.as_ref(), view);
        if place.text_only {
            let fs = place.fs.as_ref();
            let needs = |s: &&Skill| s.body(fs).is_ok_and(|body| has_command(&body));
            let shell: Vec<_> = catalog.all().filter(needs).cloned().collect();
            for skill in shell {
                catalog.withhold(&skill.name);
                if place.names.contains(&skill.name) {
                    let kind = skill.kind.name();
                    let why =
                        format!("this {kind} needs a shell command, a query runs no commands");
                    refused.push((skill.name, why));
                }
            }
        }
        let found = Self {
            catalog,
            fs: place.fs,
            named: place.names.to_vec(),
            text_only: place.text_only,
        };
        (found, refused)
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.all().next().is_none()
    }
}

/// The policy for reading a file of a skill at `path`, which the catalog has checked. The
/// limit that keeps a sidekick's own reads in its task directory is not about files the
/// person keeps elsewhere for this use. Every rule and secret name still counts.
pub(crate) fn reads(policy: &Policy, path: &Path) -> Policy {
    let mut policy = policy.clone();
    if !path.starts_with(&policy.project_root) {
        policy.worker = None;
    }
    policy
}
