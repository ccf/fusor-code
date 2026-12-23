//! The skills and commands a task can use: those its brief names and those for its files.

use std::path::Path;
use std::sync::Arc;

use fusor_agent::{TaskPlace, TaskSkills};
use fusor_config::{ReadFs, StdFs};
use fusor_policy::Policy;
use fusor_protocol::task::{GitSha, TaskBrief, TaskId, TaskKind};

use crate::base_fs::{BaseTreeFs, TaskFs};
use crate::supervisor::{Supervisor, blocking, lock};

type BaseFs = Arc<dyn ReadFs + Send + Sync>;

fn reasons(refused: &[(String, String)]) -> String {
    let each = refused.iter().map(|(name, why)| format!("{name:?}: {why}"));
    each.collect::<Vec<_>>().join(". ")
}

impl Supervisor {
    /// Refuse a brief that names what its task could not use, before anything is claimed.
    /// `tip` is the commit a private task starts from.
    pub(crate) async fn check_skills(
        &self,
        brief: &TaskBrief,
        tip: Option<&GitSha>,
    ) -> Result<(), String> {
        if brief.skills.is_empty() {
            return Ok(());
        }
        if self.lead.skills().is_none() {
            return Err("the brief names skills, and this session has none".into());
        }
        let (policy, base) = if let Some(tip) = tip {
            let next = TaskId(lock(&self.state).next_task);
            let policy = self
                .worker_policy(next, &brief.capabilities)
                .map_err(|e| e.to_string())?;
            let (h, tip) = (self.private().harness.clone(), tip.clone());
            let work = policy.project_root.clone();
            let base = blocking(move || BaseTreeFs::new(h, &tip, &work))
                .await
                .ok_or("listing the base tree panicked")?
                .map_err(|e| e.to_string())?;
            (policy, Some(Arc::new(base) as BaseFs))
        } else {
            (self.scout_policy(&lock(&self.base_policy), brief)?, None)
        };
        let Some((_, refused)) = self.task_skills(brief, policy, base).await else {
            return Err("the skills could not be read".into());
        };
        if refused.is_empty() {
            return Ok(());
        }
        let place = if tip.is_some() {
            ". A private task sees the project's skills as its base commit has them, without \
             ignored files and links"
        } else {
            ""
        };
        let why = format!(
            "the brief names skills the task cannot use. {}{place}",
            reasons(&refused)
        );
        Err(self.scanner.redact(&why).text)
    }

    /// What an attempt is told of names that were fine when its task was claimed.
    pub(crate) fn skills_gone(&self, refused: &[(String, String)]) -> Option<String> {
        let why = (!refused.is_empty()).then(|| {
            format!(
                "The brief names skills that are not available now. {}. Do the task without \
                 them and say so in your report.",
                reasons(refused)
            )
        })?;
        Some(self.scanner.redact(&why).text)
    }

    /// What a task with this brief can use, and the names it cannot. `base` has the files of
    /// a private task. Without it the task works in the live folder.
    pub(crate) async fn task_skills(
        &self,
        brief: &TaskBrief,
        policy: Policy,
        base: Option<BaseFs>,
    ) -> Option<(TaskSkills, Vec<(String, String)>)> {
        let session = self.lead.skills()?.clone();
        let mut paths = self.paths.clone();
        let live = StdFs::new(&self.parent_env);
        let fs: BaseFs = if let Some(base) = base {
            paths.cwd = policy.project_root.clone();
            paths.project_root = policy.project_root.clone();
            let work: &Path = &policy.project_root;
            Arc::new(TaskFs::new(work, base, live))
        } else {
            Arc::new(live)
        };
        let (names, files) = (brief.skills.clone(), brief.files.clone());
        let text_only = brief.kind == TaskKind::Query;
        blocking(move || {
            let place = TaskPlace {
                names: &names,
                files: &files,
                paths,
                fs,
                policy,
                text_only,
            };
            TaskSkills::find(&session, place)
        })
        .await
    }
}
