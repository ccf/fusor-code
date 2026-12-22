//! Evidence must be safe in the person's tree and, for a delegated edit,
//! in the worker's checkout. Read only metadata here, never live file bytes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use fusor_git::{fusorignore::SessionIgnore, secret};
use fusor_policy::Policy;
use fusor_tools::review::{PathChecks, normalize};

use super::{Hidden, files::Files};

pub(super) enum CommandEvidence {
    WithOutput,
    /// The command line without the names of withheld files, and its status.
    CommandOnly(Hidden),
    /// The paths in the command line cannot all be checked.
    Unreadable,
}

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

    /// The one decision about command output (critic plan, decision 4).
    /// Gates supply metadata only. A Bash reader needs explicit input files
    /// permitted both at invocation and now, with unchanged identities, and
    /// none may copy a withheld file.
    pub(super) fn command(&self, command: &super::Command<'_>, files: &Files) -> CommandEvidence {
        self.checked_command(command, files)
            .unwrap_or(CommandEvidence::Unreadable)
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
            .filter_map(|c| operands(c.command, c.cwd, checks.home()))
            .filter(|(_, reader)| *reader)
            .flat_map(|(paths, _)| paths)
            .filter_map(|path| checks.relative(&normalize(&path)).map(Path::to_owned))
            .collect()
    }

    fn checked_command(
        &self,
        command: &super::Command<'_>,
        files: &Files,
    ) -> Option<CommandEvidence> {
        let excluded = &files.excluded;
        let checks = self.checks();
        // A lead can name an absolute takeover operand from its own
        // working directory. Still check input files against the task root.
        let cwd_checks = if checks.relative(command.cwd).is_some() {
            checks
        } else {
            &self.lead
        };
        let dir = cwd_checks.relative(command.cwd)?;
        if self.ignore.is_none()
            || !command.cwd.is_absolute()
            || !regular_directory(cwd_checks.root()?, dir)
        {
            return None;
        }
        let (mut paths, reader) = operands(command.command, command.cwd, checks.home())?;
        if !reader {
            paths.extend(self.indirect(command.command, command.cwd)?);
        }
        let mut names = BTreeSet::new();
        for path in paths.iter().map(|p| normalize(p)) {
            if self.withheld(&path, dir, excluded) {
                let relative = checks.relative(&path).or_else(|| self.lead.relative(&path));
                names.extend(relative.map(Path::to_owned));
                names.extend(path.file_name().map(PathBuf::from));
                names.insert(path);
            }
        }
        if names.is_empty() {
            let eligible = reader
                && !matches!(command.status, super::CommandStatus::Gate(_))
                && command.invocation.is_some_and(|run| {
                    paths.iter().all(|path| {
                        checks
                            .relative(&normalize(path))
                            .is_some_and(|p| !files.unsafe_inputs.contains(p))
                            && run.matches(command.command, command.cwd, path)
                    })
                });
            return Some(if eligible {
                CommandEvidence::WithOutput
            } else {
                CommandEvidence::CommandOnly(Hidden(None))
            });
        }
        let names: Vec<_> = names.iter().map(|p| p.to_str()).collect::<Option<_>>()?;
        let hidden = Hidden::new(&names).ok()?;
        // Quotes or escapes can spell a name in another way. Read the line
        // again to see that no withheld file is left in it.
        let shown = hidden
            .scrub(command.command)
            .replace("[withheld]", "withheld");
        let (mut left, _) = operands(&shown, command.cwd, checks.home())?;
        left.extend(self.indirect(&shown, command.cwd)?);
        (!left
            .iter()
            .any(|p| self.withheld(&normalize(p), dir, excluded)))
        .then_some(CommandEvidence::CommandOnly(hidden))
    }

    /// Files that a command can read although the policy lists no operand
    /// for them: a path in a Git revision, and a name in inline code. Code
    /// can also build a name from parts, which nothing here can follow.
    fn indirect(&self, line: &str, cwd: &Path) -> Option<BTreeSet<PathBuf>> {
        let commands = fusor_policy::split_commands(line).ok()?;
        let mut dirs = fusor_policy::path_operands(line, cwd, self.checks().home())
            .ok()?
            .cwds;
        // A revision path starts at the top of the repository.
        let tasks = self.task.iter().chain([&self.lead]);
        dirs.extend(tasks.filter_map(|checks| checks.root().map(Path::to_owned)));
        let mut paths = BTreeSet::new();
        for word in commands
            .iter()
            .filter(|c| c.argv.iter().any(|word| program(word) == "git"))
            .flat_map(|c| &c.argv)
        {
            for (at, _) in word.match_indices(':') {
                let path = revision_path(&word[at + 1..]);
                if !path.is_empty() {
                    paths.extend(dirs.iter().map(|dir| dir.join(path)));
                }
            }
        }
        if commands
            .iter()
            .any(|c| c.argv.iter().any(|word| runs_code(word)))
        {
            let part = |c: char| c.is_alphanumeric() || "_-+@~./".contains(c);
            let words: BTreeSet<_> = line.split(|c| !part(c)).filter(|w| !w.is_empty()).collect();
            for word in words {
                // Most words in code are not files, and an ignored directory
                // such as `build` can share its name with a variable.
                paths.extend(
                    dirs.iter()
                        .map(|dir| dir.join(word))
                        .filter(|path| path.symlink_metadata().is_ok_and(|meta| !meta.is_dir())),
                );
            }
        }
        Some(paths)
    }

    fn withheld(&self, full: &Path, dir: &Path, excluded: &BTreeSet<PathBuf>) -> bool {
        let relative = self
            .task
            .as_ref()
            .and_then(|task| task.relative(full))
            .or_else(|| self.lead.relative(full));
        match relative {
            Some(path) => {
                !path.as_os_str().is_empty()
                    && (path.ancestors().any(|p| excluded.contains(p))
                        || !self.allows_from(path, dir))
            }
            // Another task's checkout has restrictions this review cannot see.
            None => secret::is_secret_name(full) || self.lead.in_tasks(full),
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

/// The files a command line names. True marks a single reader whose output
/// can come only from these files. For others the policy also lists words that
/// may not be files, such as the "head" in "nice head f".
fn operands(line: &str, cwd: &Path, home: &Path) -> Option<(Vec<PathBuf>, bool)> {
    let ops = fusor_policy::path_operands(line, cwd, home).ok()?;
    if !ops.exec_unresolved
        && ops
            .paths
            .iter()
            .all(|op| op.literal && op.access == fusor_policy::Access::Read)
        && let Ok([simple]) = fusor_policy::split_commands(line).as_deref()
        && let Some(files) = super::reader::inputs(simple)
    {
        let files: Vec<_> = files.into_iter().map(|name| cwd.join(name)).collect();
        let listed = files
            .iter()
            .all(|file| ops.paths.iter().any(|op| op.path == *file));
        return Some((files, listed));
    }
    Some((ops.paths.into_iter().map(|op| op.path).collect(), false))
}

fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The path in `HEAD:path`, `:0:path`, `-L1,5:path` or `:(top)path`, given
/// the text after a colon.
fn revision_path(text: &str) -> &str {
    let text = match text.strip_prefix('(').and_then(|t| t.split_once(')')) {
        Some((_, path)) => path,
        None => text,
    };
    text.trim_start_matches(['/', '!', '^'])
}

/// Whether a program takes code on its command line that can open files.
fn runs_code(word: &str) -> bool {
    let name = program(word).trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    matches!(
        name,
        "python"
            | "pypy"
            | "perl"
            | "ruby"
            | "node"
            | "nodejs"
            | "deno"
            | "bun"
            | "php"
            | "lua"
            | "awk"
            | "gawk"
            | "mawk"
            | "sed"
    )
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
