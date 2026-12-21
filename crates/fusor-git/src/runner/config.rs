//! Config inputs for a landing. Use Git's own include traversal, in the
//! same environment and directory as the lookups that select the rules.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{GitError, UserGit, argv, base_command, failed, output};

impl UserGit {
    /// Include the search paths even when they are empty or absent. Such
    /// files supply no entries to --show-origin until a setting is added.
    pub(crate) fn config_files(&self) -> Result<BTreeSet<PathBuf>, GitError> {
        let cwd = self.folder.as_deref().unwrap_or(&self.git_dir);
        let mut files = BTreeSet::new();
        if let Some(path) = self.env.var("GIT_CONFIG_GLOBAL") {
            if !path.is_empty() {
                files.insert(cwd.join(path));
            }
        } else {
            if let Some(home) = self.env.home() {
                files.insert(cwd.join(home).join(".gitconfig"));
            }
            let xdg = self
                .env
                .var("XDG_CONFIG_HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .or_else(|| self.env.home().map(|home| home.join(".config")));
            if let Some(dir) = xdg {
                files.insert(cwd.join(dir).join("git/config"));
            }
        }
        if let Some(system) = self.system_config(cwd)? {
            files.insert(system);
        }

        // Ask for names only. Unrelated settings can contain credentials.
        let mut includes = false;
        self.config_origins(&["--name-only", "--list"], |origin, key| {
            if let Some(file) = origin {
                files.insert(file);
            }
            includes |= key == b"include.path" || key.starts_with(b"includeif.");
        })?;
        if includes {
            // A directive can point at an empty file, or a file which
            // doesn't yet exist. Git reports directives for inactive
            // conditions too, so expand special paths individually.
            let mut targets = BTreeSet::new();
            self.config_origins(
                &["--get-regexp", r"^include(if\..*)?\.path$"],
                |origin, entry| {
                    if let Some(value) = entry.splitn(2, |&c| c == b'\n').nth(1)
                        && !value.is_empty()
                    {
                        let base = origin.as_deref().and_then(Path::parent).unwrap_or(cwd);
                        targets.insert((base.to_owned(), OsStr::from_bytes(value).to_owned()));
                    }
                },
            )?;
            for (base, target) in targets {
                let Some(path) = self.include_path(&base, &target)? else {
                    continue;
                };
                // An inaccessible inactive include must not block a landing.
                // Actual origins above are always required.
                match path.metadata() {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => continue,
                    _ => {
                        files.insert(path);
                    }
                }
            }
        }
        Ok(files)
    }

    fn include_path(&self, base: &Path, target: &OsStr) -> Result<Option<PathBuf>, GitError> {
        let bytes = target.as_bytes();
        if !bytes.starts_with(b"~") && !bytes.starts_with(b"%(prefix)/") {
            return Ok(Some(base.join(target)));
        }
        if let Some(rest) = bytes.strip_prefix(b"~/") {
            return Ok(self
                .env
                .home()
                .map(|home| home.join(OsStr::from_bytes(rest))));
        }
        // Use Git's own ~user and installation prefix expansion. An
        // unresolvable user in an inactive includeIf is not a config error.
        let mut cmd = self.command("config");
        cmd.args([
            "--file",
            "/dev/null",
            "--type=path",
            "--null",
            "--get",
            "--default",
        ])
        .arg(target)
        .arg("fusor.path");
        let out = output(cmd, None)?;
        if !out.status.success() {
            return Ok(None);
        }
        let path = out
            .stdout
            .strip_suffix(&[0])
            .ok_or_else(|| GitError::Refused("cannot resolve Git include path".into()))?;
        Ok(Some(PathBuf::from(OsStr::from_bytes(path))))
    }

    fn system_config(&self, cwd: &Path) -> Result<Option<PathBuf>, GitError> {
        if self.env.var("GIT_CONFIG_NOSYSTEM") == Some(OsStr::new("1")) {
            return Ok(None);
        }
        let mut cmd = base_command(cwd);
        self.env.apply(&mut cmd);
        cmd.args(["var", "GIT_CONFIG_SYSTEM"]);
        let args = argv(&cmd);
        let out = output(cmd, None)?;
        match out.status.code() {
            Some(0) => {
                let path = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
                Ok((!path.is_empty()).then(|| cwd.join(OsStr::from_bytes(path))))
            }
            Some(1) => Ok(None),
            // Older Git lacks this variable. --show-origin still supplies
            // the actual system file whenever it contributes settings.
            Some(129) => Ok(Some(
                cwd.join(
                    self.env
                        .var("GIT_CONFIG_SYSTEM")
                        .unwrap_or(OsStr::new("/etc/gitconfig")),
                ),
            )),
            _ => Err(failed(args, &out)),
        }
    }

    fn config_origins(
        &self,
        args: &[&str],
        mut visit: impl FnMut(Option<PathBuf>, &[u8]),
    ) -> Result<(), GitError> {
        let mut cmd = self.command("config");
        let cwd = self.folder.as_deref().unwrap_or(&self.git_dir);
        cmd.args(["--null", "--includes", "--show-origin"])
            .args(args);
        let args = argv(&cmd);
        let out = output(cmd, None)?;
        match out.status.code() {
            Some(0) => {}
            Some(1) if out.stdout.is_empty() => return Ok(()),
            _ => return Err(failed(args, &out)),
        }
        let invalid = || GitError::Refused("cannot identify Git config sources".into());
        let mut fields = out
            .stdout
            .strip_suffix(&[0])
            .ok_or_else(invalid)?
            .split(|&c| c == 0);
        while let Some(source) = fields.next() {
            let origin = source
                .strip_prefix(b"file:")
                .map(|p| cwd.join(OsStr::from_bytes(p)));
            visit(origin, fields.next().ok_or_else(invalid)?);
        }
        Ok(())
    }
}
