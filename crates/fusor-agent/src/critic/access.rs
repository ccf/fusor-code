//! Evidence must be safe in the person's tree and, for a delegated edit,
//! in the worker's checkout. Read only metadata here, never live file bytes.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use fusor_git::{fusorignore::SessionIgnore, secret};
use fusor_policy::{PermissionMode, Policy, ToolCall, evaluate};
use fusor_protocol::Decision;
use serde_json::json;

pub(super) enum CommandEvidence {
    WithOutput,
    CommandOnly,
    SensitivePath,
}

pub(super) struct Access<'a> {
    lead: Checks<'a>,
    task: Option<Checks<'a>>,
    ignore: Option<&'a SessionIgnore>,
}

impl<'a> Access<'a> {
    pub(super) fn new(
        lead: &'a Policy,
        task: Option<&'a Policy>,
        ignore: &'a SessionIgnore,
    ) -> Self {
        let lead = Checks::new(lead);
        // Each review refreshes the session's accumulating matcher. Never use
        // stale rules alone after an unreadable or unsafe replacement.
        let same_root = ignore
            .user_root()
            .canonicalize()
            .is_ok_and(|root| lead.root.as_ref() == Some(&root));
        Self {
            lead,
            task: task.map(Checks::new),
            ignore: (same_root && ignore.refresh().is_ok()).then_some(ignore),
        }
    }

    pub(super) fn command(
        &self,
        command: &super::Command<'_>,
        excluded: &BTreeSet<PathBuf>,
    ) -> CommandEvidence {
        use CommandEvidence::*;
        let checks = self.task.as_ref().unwrap_or(&self.lead);
        let Some(root) = &checks.root else {
            return SensitivePath;
        };
        let Some(dir) = checks.relative(command.cwd) else {
            return SensitivePath;
        };
        if self.ignore.is_none() || !command.cwd.is_absolute() || !regular_directory(root, dir) {
            return SensitivePath;
        }
        let Ok(ops) = fusor_policy::path_operands(command.command, command.cwd, &checks.read.home)
        else {
            return CommandOnly;
        };
        let protected = |path: &Path| {
            path.ancestors().any(|p| excluded.contains(p)) || !self.allows_from(path, dir)
        };
        let commands = fusor_policy::split_commands(command.command);
        if !ops.exec_unresolved
            && ops
                .paths
                .iter()
                .all(|op| op.literal && op.access == fusor_policy::Access::Read)
            && let Ok([simple]) = commands.as_deref()
            && let Some(files) = super::reader::inputs(simple)
        {
            // The policy also lists words such as the "head" in "nice head f".
            // Only actual file arguments can justify including output.
            let mut allowed = true;
            for name in files {
                let full = command.cwd.join(name);
                let Some(path) = checks.relative(&full) else {
                    return SensitivePath;
                };
                if protected(path) {
                    return SensitivePath;
                }
                allowed &= ops.paths.iter().any(|op| op.path == full)
                    && root
                        .join(path)
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file());
            }
            return if allowed { WithOutput } else { CommandOnly };
        }
        // Even a non-reader's command line may reveal a protected name.
        if ops
            .paths
            .iter()
            .filter_map(|op| checks.relative(&op.path))
            .any(|path| !path.as_os_str().is_empty() && protected(path))
        {
            SensitivePath
        } else {
            CommandOnly
        }
    }

    pub(super) fn allows(&self, path: &Path) -> bool {
        self.allows_from(path, Path::new(""))
    }

    fn allows_from(&self, path: &Path, dir: &Path) -> bool {
        let (Some(ignore), Some(text)) = (self.ignore, path.to_str()) else {
            return false;
        };
        // With links below either root refused, the relative spelling is
        // identical in both trees and under the resolved roots.
        !text.chars().any(char::is_control)
            && !text.contains(['\u{2028}', '\u{2029}'])
            && text.split('/').all(|s| !matches!(s, "" | "." | ".."))
            && !secret::is_secret_name(path)
            && !ignore.matches_as_written(path, false)
            && !ignore.matches_as_written(path, true)
            && self.lead.allows(path, dir)
            && self.task.as_ref().is_none_or(|task| task.allows(path, dir))
    }
}

fn regular_directory(root: &Path, relative: &Path) -> bool {
    let mut path = root.to_owned();
    relative.components().all(|c| {
        if !matches!(c, std::path::Component::Normal(_)) {
            return false;
        }
        path.push(c);
        path.symlink_metadata().is_ok_and(|m| m.is_dir())
    })
}

struct Checks<'a> {
    read: &'a Policy,
    edit: Policy,
    root: Option<PathBuf>,
}

impl<'a> Checks<'a> {
    fn new(read: &'a Policy) -> Self {
        // Retain all rules, including worker limits, on the dry edit. A
        // bypass or a person's past approval must not admit a protected path.
        let mut edit = read.clone();
        edit.mode = PermissionMode::AcceptEdits;
        edit.unattended = true;
        Self {
            read,
            edit,
            root: read.project_root.canonicalize().ok(),
        }
    }

    fn relative<'p>(&self, path: &'p Path) -> Option<&'p Path> {
        path.strip_prefix(&self.read.project_root)
            .ok()
            .or_else(|| path.strip_prefix(self.root.as_ref()?).ok())
    }

    fn allows(&self, path: &Path, dir: &Path) -> bool {
        let Some(root) = self.root.as_ref() else {
            return false;
        };
        let mut current = root.clone();
        for part in path {
            current.push(part);
            match current.symlink_metadata() {
                Ok(meta) if meta.is_dir() || meta.is_file() => {}
                // Deletions and task additions may have no live counterpart.
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                _ => return false,
            }
        }
        let written = &self.read.project_root;
        // Retain the root check, and also honor cwd-relative rules such as
        // Read(./local) in the directory where the command actually ran.
        let allowed = |base: &Path| {
            let full = base.join(path);
            self.allowed_at(base, &full)
                && (dir.as_os_str().is_empty() || self.allowed_at(&base.join(dir), &full))
        };
        allowed(written) && (written == root || allowed(root))
    }

    fn allowed_at(&self, cwd: &Path, full: &Path) -> bool {
        let Some(name) = full.to_str() else {
            return false;
        };
        let input = json!({"file_path": name});
        let allowed = |tool, policy: &Policy| {
            let call = ToolCall {
                tool,
                input: &input,
                cwd,
            };
            matches!(evaluate(policy, &call), Decision::Allow)
        };
        allowed("Read", self.read) && allowed("Edit", &self.edit)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use fusor_config::{ConfigPaths, RuleOrigin, Scope, StdFs};
    use fusor_git::fusorignore::SessionIgnore;
    use fusor_policy::{PermissionMode, Policy, Rule, parse_rule};
    use fusor_protocol::task::Capabilities;

    use super::Access;

    fn fixture(dir: &Path) -> (Policy, SessionIgnore) {
        let root = dir.join("project");
        let home = dir.join("home");
        let fusor = home.join(".fusor");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(&fusor).unwrap();
        let policy = Policy::new(
            PermissionMode::BypassPermissions,
            false,
            &root,
            &home,
            &fusor,
        );
        let ignore = SessionIgnore::load(&root, &fusor, None, None).unwrap();
        (policy, ignore)
    }

    fn rule(root: &Path, text: &str) -> Rule {
        parse_rule(
            text,
            RuleOrigin {
                scope: Scope::Flag,
                base_dir: root.to_owned(),
            },
        )
        .unwrap()
    }

    #[test]
    fn dry_edit_keeps_asks_denials_and_protected_paths_even_in_bypass() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut lead, ignore) = fixture(tmp.path());
        let root = &lead.project_root;
        lead.allow.push(rule(root, "Edit"));
        lead.ask
            .extend([rule(root, "Read(/asked)"), rule(root, "Edit(/confirm)")]);
        lead.deny
            .extend([rule(root, "Read(/private)"), rule(root, "Edit(/locked)")]);
        let access = Access::new(&lead, None, &ignore);
        for path in [
            "asked",
            "confirm",
            "private",
            "locked",
            ".fusor/settings.json",
            ".cargo/config.toml",
            ".fusorignore",
            "a/credentials.json",
            "sub/.ssh/k",
        ] {
            assert!(!access.allows(Path::new(path)), "{path}");
        }
        assert!(access.allows(Path::new("deleted/file")));
        assert_eq!(lead.mode, PermissionMode::BypassPermissions);
        assert!(!lead.unattended);
        lead.mode = PermissionMode::Plan;
        assert!(Access::new(&lead, None, &ignore).allows(Path::new("new.rs")));
    }

    #[test]
    fn review_refreshes_exclusions_and_withholds_on_refresh_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let (lead, ignore) = fixture(tmp.path());
        let repo = lead.project_root.join(".fusorignore");
        fs::write(&repo, "cache/\n").unwrap();
        fs::write(lead.fusor_dir.join("fusorignore"), "mine\n").unwrap();
        let access = Access::new(&lead, None, &ignore);
        assert!(!access.allows(Path::new("Cache/data")));
        assert!(!access.allows(Path::new("mine")));
        assert!(access.allows(Path::new("safe")));
        fs::remove_file(&repo).unwrap();
        assert!(!Access::new(&lead, None, &ignore).allows(Path::new("cache/data")));
        symlink("missing", &repo).unwrap();
        assert!(!Access::new(&lead, None, &ignore).allows(Path::new("safe")));
    }

    #[test]
    fn checks_both_root_spellings_and_refuses_links_in_the_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut lead, ignore) = fixture(tmp.path());
        let root = &lead.project_root;
        let alias = tmp.path().join("alias");
        symlink(root, &alias).unwrap();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/file"), "ok").unwrap();
        symlink("dir", root.join("alias")).unwrap();
        symlink("dir/file", root.join("link")).unwrap();
        symlink("gone", root.join("dangling")).unwrap();
        lead.deny.push(rule(root, "Read(/resolved)"));
        lead.deny.push(rule(&alias, "Read(/written)"));
        lead.project_root = alias;
        let access = Access::new(&lead, None, &ignore);
        assert!(access.allows(Path::new("dir/file")));
        for path in [
            "resolved",
            "written",
            "alias/file",
            "link",
            "dangling",
            "",
            "/file",
            "../file",
            "dir/../file",
        ] {
            assert!(!access.allows(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn applies_lead_and_worker_restrictions_in_their_own_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut lead, ignore) = fixture(tmp.path());
        let env = [("HOME".to_owned(), lead.home.to_str().unwrap().to_owned())].into();
        let paths = ConfigPaths::from_env(&env, &lead.project_root, &StdFs::new(&env));
        let task = paths.tasks_dir.join("s/t1");
        let work = task.join("work");
        fs::create_dir_all(&work).unwrap();
        symlink("safe", work.join("alias")).unwrap();
        let caps = Capabilities {
            deny: vec!["Read(/task-private)".into(), "Edit(/task-locked)".into()],
            ..Default::default()
        };
        let worker =
            Policy::for_worker(&lead, &task, &work, &paths, &lead.project_root, &caps).unwrap();
        lead.deny
            .push(rule(&lead.project_root, "Read(/lead-private)"));
        let access = Access::new(&lead, Some(&worker), &ignore);
        assert!(access.allows(Path::new("safe")));
        for path in ["lead-private", "task-private", "task-locked", "alias"] {
            assert!(!access.allows(Path::new(path)), "{path}");
        }
    }
}
