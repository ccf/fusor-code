//! Reopen the recorded session history for a saved landing or task.
//! A supported checkout shares one history. Before the first commit each
//! session has its own, so a fresh launch cannot borrow an earlier one.

use fusor_config::ConfigPaths;
use fusor_git::{HarnessRepo, UserRepo};
use fusor_protocol::journal::JournalEntry;
use fusor_store::SessionId;
use fusor_supervisor::reconcile;

use crate::headless::DelegationIn;

/// Open only the history recorded for this session. Inspection also works
/// after repository creation or a change of root identity.
pub(crate) fn saved(
    paths: &ConfigPaths,
    session: &SessionId,
    entries: &[JournalEntry],
) -> Result<HarnessRepo, String> {
    let root = paths
        .project_root
        .canonicalize()
        .map_err(|_| "cannot identify this folder")?;
    if !reconcile::can_inspect(&root, entries) {
        return Err("the session has no saved history for this folder".into());
    }
    for entry in entries {
        if let JournalEntry::SessionInit {
            repo,
            harness_repo,
            branch,
            ..
        } = entry
        {
            return HarnessRepo::open_saved(
                &paths.fusor_dir,
                repo,
                &session.to_string(),
                branch,
                harness_repo,
            )
            .map_err(|_| "cannot open the saved history for this folder".to_owned());
        }
    }
    Err("the session has no saved history for this folder".into())
}

/// A resume needs the original identity as well as the recorded history.
/// A fresh launch may finish queues from an existing shared repository.
pub(crate) async fn for_recovery(
    d: &DelegationIn,
    user: &UserRepo,
) -> Result<Option<(UserRepo, HarnessRepo)>, String> {
    let (paths, repo) = (d.paths.clone(), user.clone());
    let (store, resume, scanner) = (d.store.clone(), d.resume, d.scanner.clone());
    tokio::task::spawn_blocking(move || -> Result<_, String> {
        if let Some(id) = resume {
            let entries: Vec<_> = store
                .read_journal(&id)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|r| r.entry)
                .collect();
            if entries
                .iter()
                .any(|e| matches!(e, JournalEntry::SessionInit { .. }))
            {
                reconcile::check_identity(&repo, &entries)?;
                let user = repo
                    .for_copy(&paths, &id.to_string(), &scanner)
                    .map_err(|e| e.to_string())?;
                let history = saved(&paths, &id, &entries)?;
                return Ok(Some((user, history)));
            }
        }
        if repo.is_private() {
            return Ok(None);
        }
        let h = HarnessRepo::open_or_create(&paths.fusor_dir, &repo).map_err(|e| e.to_string())?;
        Ok(Some((repo, h)))
    })
    .await
    .map_err(|e| e.to_string())?
}
