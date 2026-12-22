//! Evidence must be safe in the person's tree and, for a delegated edit,
//! in the worker's checkout. Read only metadata here, never live file bytes.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use fusor_git::{fusorignore::SessionIgnore, secret};
use fusor_policy::Policy;
use fusor_tools::review::{PathChecks, normalize};

use super::files::{Files, Line};

pub(super) struct Access<'a> {
    lead: PathChecks<'a>,
    task: Option<PathChecks<'a>>,
    ignore: Option<&'a SessionIgnore>,
}

impl<'a> Access<'a> {
    pub(super) fn new(
        lead: &'a Policy,
        task: Option<&'a Policy>,
        ignore: &'a SessionIgnore,
    ) -> Self {
        let lead = PathChecks::new(lead);
        // Each review refreshes the session's accumulating matcher. Never use
        // stale rules alone after an unreadable or unsafe replacement.
        let same_root = ignore
            .user_root()
            .canonicalize()
            .is_ok_and(|root| lead.root() == Some(root.as_path()));
        Self {
            lead,
            task: task.map(PathChecks::new),
            ignore: (same_root && ignore.refresh().is_ok()).then_some(ignore),
        }
    }

    /// The checkout whose files the review covers.
    fn checks(&self) -> &PathChecks<'a> {
        self.task.as_ref().unwrap_or(&self.lead)
    }

    /// Files in the reviewed checkout whose output a command could show.
    /// Their blobs must be compared with those of withheld files.
    pub(super) fn inputs(&self, commands: &[super::Command<'_>]) -> BTreeSet<PathBuf> {
        let checks = self.checks();
        commands
            .iter()
            .filter(|c| c.invocation.is_some())
            .filter_map(|c| reader_files(c.command, c.cwd, checks.home()))
            .flatten()
            .filter_map(|path| checks.relative(&normalize(&path)).map(Path::to_owned))
            .collect()
    }

    /// The one decision about command output (critic plan, decision 4).
    /// Gates supply metadata only. A Bash reader needs explicit input files
    /// permitted both at invocation and now, with unchanged identities, and
    /// none may copy a withheld file.
    pub(super) fn shows_output(&self, command: &super::Command<'_>, files: &Files) -> bool {
        self.checked_output(command, files).unwrap_or(false)
    }

    fn checked_output(&self, command: &super::Command<'_>, files: &Files) -> Option<bool> {
        let checks = self.checks();
        // A lead can name an absolute takeover operand from its own
        // working directory. Still check input files against the task root.
        let cwd_checks = if checks.relative(command.cwd).is_some() {
            checks
        } else {
            &self.lead
        };
        let dir = cwd_checks.relative(command.cwd)?;
        let run = command.invocation?;
        let paths = reader_files(command.command, command.cwd, checks.home())?;
        Some(
            self.ignore.is_some()
                && command.cwd.is_absolute()
                && regular_directory(cwd_checks.root()?, dir)
                && !matches!(command.status, super::CommandStatus::Gate(_))
                && paths.iter().all(|path| {
                    let full = normalize(path);
                    !self.withheld(&full, dir, &files.excluded)
                        && checks
                            .relative(&full)
                            .is_some_and(|p| !files.unsafe_inputs.contains(p))
                        && run.matches(command.command, command.cwd, path)
                }),
        )
    }

    fn relative<'p>(&self, full: &'p Path) -> Option<&'p Path> {
        self.checks()
            .relative(full)
            .or_else(|| self.lead.relative(full))
    }

    fn withheld(&self, full: &Path, dir: &Path, excluded: &BTreeSet<PathBuf>) -> bool {
        match self.relative(full) {
            Some(path) => {
                !path.as_os_str().is_empty()
                    && (path.ancestors().any(|p| excluded.contains(p))
                        || !self.allows_from(path, dir))
            }
            None => self.outside(full),
        }
    }

    /// Another task's checkout has restrictions this review cannot see.
    fn outside(&self, full: &Path) -> bool {
        secret::is_secret_name(full) || self.lead.in_tasks(full)
    }

    pub(super) fn allows(&self, path: &Path) -> bool {
        self.allows_from(path, Path::new(""))
    }

    fn allows_from(&self, path: &Path, dir: &Path) -> bool {
        self.listed(path) == Some(false)
            && self.lead.allows(path, dir)
            && self.task.as_ref().is_none_or(|task| task.allows(path, dir))
    }

    /// Whether the exclusions or a secret name cover a path in the project.
    /// None if that cannot be told.
    fn listed(&self, path: &Path) -> Option<bool> {
        let (ignore, text) = (self.ignore?, path.to_str()?);
        // With links below either root refused, the relative spelling is
        // identical in both trees and under the resolved roots.
        (!text.chars().any(char::is_control)
            && !text.contains(['\u{2028}', '\u{2029}'])
            && text.split('/').all(|s| !matches!(s, "" | "." | "..")))
        .then(|| {
            secret::is_secret_name(path)
                || ignore.matches_as_written(path, false)
                || ignore.matches_as_written(path, true)
        })
    }

    /// Replace the names of withheld files in a command line: those that this
    /// request changed, and the operands that the policy reads from the line.
    /// Anything else that the line spells out stays, since the contents of a
    /// withheld file are never sent. None if an operand's name is not in the
    /// text as such, because quotes or escapes spell it.
    pub(super) fn hide_names(
        &self,
        command: &super::Command<'_>,
        files: &Files,
        lines: &mut [Line],
    ) -> Option<bool> {
        let (cwd, home) = (command.cwd, self.checks().home());
        let mut names = BTreeSet::new();
        for path in &files.changed {
            names.extend(path.to_str().map(str::to_owned));
            names.extend(file_name(path));
        }
        // Without operands only the names of changed files are known.
        let ops = fusor_policy::path_operands(command.command, cwd, home).unwrap_or_default();
        for op in &ops.paths {
            let Some(full) = self.withheld_file(&op.path, cwd, files) else {
                continue;
            };
            let spelled = spellings(&op.path, &ops.cwds, home);
            let relative = self.relative(&full).and_then(Path::to_str);
            let own: Vec<_> = (spelled.into_iter())
                .chain(relative.map(str::to_owned))
                .chain(file_name(&full))
                .collect();
            if !lines.iter().any(|line| replace(&line.text, &own).is_some()) {
                return None;
            }
            names.extend(own);
        }
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort_by_key(|name| Reverse(name.len()));
        let mut changed = false;
        for line in lines {
            if let Some(text) = replace(&line.text, &names) {
                line.text = text;
                changed = true;
            }
        }
        Some(changed)
    }

    /// The normalized path of an operand if it names a file that the critic may
    /// not see: one that exists, or one that this request removed.
    fn withheld_file(&self, path: &Path, cwd: &Path, files: &Files) -> Option<PathBuf> {
        let full = normalize(path);
        // Git's own files, such as HEAD, share their names with revisions.
        if full.iter().any(|part| part == ".git") {
            return None;
        }
        let relative = self.relative(&full);
        if relative.is_some_and(|path| files.changed.contains(path)) {
            return Some(full);
        }
        if path.metadata().ok()?.is_dir() {
            return None;
        }
        // A link such as `.venv/bin/python` is judged by its own name and by
        // the file it leads to. The rules refuse any link as an operand.
        let named = match relative {
            Some(path) => {
                path.ancestors().any(|p| files.excluded.contains(p))
                    || self.listed(path) != Some(false)
            }
            None => self.outside(&full),
        };
        let dir = self.relative(cwd).unwrap_or(Path::new(""));
        let target = path.canonicalize().ok()?;
        (named || self.withheld(&target, dir, &files.excluded)).then_some(full)
    }
}

fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_owned())
}

/// The ways a line can write an operand that the policy joined to one of these
/// directories, or whose `~` or `$HOME` it expanded.
fn spellings(path: &Path, dirs: &[PathBuf], home: &Path) -> Vec<String> {
    let below = |dir: &Path| path.to_str()?.strip_prefix(dir.join("").to_str()?);
    let mut all: Vec<_> = path.to_str().map(str::to_owned).into_iter().collect();
    all.extend(dirs.iter().filter_map(|dir| below(dir)).map(str::to_owned));
    if let Some(rest) = below(home) {
        all.extend(["~", "$HOME", "${HOME}"].map(|start| format!("{start}/{rest}")));
    }
    // `cd gone/` joins to the directory itself and leaves nothing below it.
    all.retain(|name| !name.is_empty());
    all
}

/// Replace each name that is not part of a longer word, the first in the list
/// that fits. None if there is none.
fn replace(text: &str, names: &[String]) -> Option<String> {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || "_-.".contains(c));
    let (mut out, mut rest, mut before) = (String::new(), text, None);
    let mut found = false;
    while let Some(first) = rest.chars().next() {
        let name = names.iter().find(|name| {
            rest.strip_prefix(name.as_str()).is_some_and(|after| {
                !(word(before) && word(Some(first)))
                    // A full stop after the name can end a sentence.
                    && !(word(name.chars().next_back())
                        && word(after.trim_start_matches('.').chars().next()))
            })
        });
        let len = name.map_or(first.len_utf8(), String::len);
        out.push_str(name.map_or(&rest[..len], |_| "[withheld]"));
        found |= name.is_some();
        before = rest[..len].chars().next_back();
        rest = &rest[len..];
    }
    found.then_some(out)
}

/// The files that supply the output of a single reader. None if the command
/// line is anything else, or the policy lists other files for it.
fn reader_files(line: &str, cwd: &Path, home: &Path) -> Option<Vec<PathBuf>> {
    let ops = fusor_policy::path_operands(line, cwd, home).ok()?;
    let read =
        |op: &fusor_policy::PathOperand| op.literal && op.access == fusor_policy::Access::Read;
    if ops.exec_unresolved || !ops.paths.iter().all(read) {
        return None;
    }
    let commands = fusor_policy::split_commands(line).ok()?;
    let [simple] = commands.as_slice() else {
        return None;
    };
    let files: Vec<_> = super::reader::inputs(simple)?
        .into_iter()
        .map(|name| cwd.join(name))
        .collect();
    files
        .iter()
        .all(|file| ops.paths.iter().any(|op| op.path == *file))
        .then_some(files)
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
