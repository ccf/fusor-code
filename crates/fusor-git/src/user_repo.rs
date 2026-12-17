//! The user's repo, read only through [`UserGit`] plumbing that loads no work tree.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use fusor_protocol::journal::BranchState;
use fusor_protocol::task::GitSha;
use sha2::{Digest, Sha256};

use crate::runner::{self, GitError, UserEnv, UserGit};

/// The ignore sources a capture or snapshot walk applies on top of each directory's
/// `.gitignore`. [`UserRepo::ignore_sources`] fills the user repo's; callers push more (a task
/// capture adds the harness repo's `info/exclude`, a snapshot the landing stage pattern).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreSources {
    pub info_exclude: Vec<PathBuf>,
    pub excludes_file: Option<PathBuf>,
    pub ignorecase: bool,
    pub extra: Vec<String>,
}

/// Rule 4's command-valued settings, as one `git config --get-regexp` pattern: rule 4's list,
/// plus the settings of the same kind that run on the user's ordinary git use (`diff.*.command`,
/// the signing programs, the SSH command, credential helpers, editors, the pager and `!`
/// aliases).
const PROGRAM_SETTINGS: &str = concat!(
    r"^(core\.(hookspath|fsmonitor|sshcommand|editor|pager)",
    r"|filter\..*\.(clean|smudge|process)",
    r"|diff\..*\.(textconv|command)|diff\.external",
    r"|merge\..*\.driver",
    r"|gpg\.program|gpg\..*\.program",
    r"|credential\.helper|credential\..*\.helper",
    r"|sequence\.editor",
    r"|alias\..*)$",
);

/// Known hook managers, flagged whether or not the base has them, since a result may add one.
const HOOK_MANAGERS: [&str; 3] = [".husky", "lefthook.yml", ".pre-commit-config.yaml"];

/// The attributes that make git convert content between the index and the work tree (Ruling 48).
pub(crate) const CONVERSION_ATTRS: [&str; 5] =
    ["filter", "text", "eol", "ident", "working-tree-encoding"];

/// The user's repo: its work tree root and a [`UserGit`] on its git dir.
#[derive(Debug, Clone)]
pub struct UserRepo {
    root: PathBuf,
    git: UserGit,
    common_dir: PathBuf,
}

impl UserRepo {
    /// Finds the repo holding `project_root`, with the process's `HOME`, `XDG_CONFIG_HOME` and
    /// git config variables, and refuses the repos in Ruling 40. A git older than
    /// [`MIN_GIT_VERSION`](crate::MIN_GIT_VERSION) is refused first.
    pub fn discover(project_root: &Path) -> Result<UserRepo, GitError> {
        Self::discover_in(project_root, UserEnv::from_process())
    }

    /// [`UserRepo::discover`] with an explicit environment, for tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn discover_with(project_root: &Path, env: UserEnv) -> Result<UserRepo, GitError> {
        Self::discover_in(project_root, env)
    }

    fn discover_in(project_root: &Path, env: UserEnv) -> Result<UserRepo, GitError> {
        // Before discovery, whose `rev-parse --path-format` needs git 2.31, so an old git
        // gets the version message rather than "not a work tree".
        runner::require_git_version()?;
        // A damaged repository or one git refuses to open does not need `git init`.
        // So a `.git` entry in the root or in any directory above it keeps the refusal:
        // a directory, a file or a link, dangling or not. The walk reads each entry
        // itself, follows no link and ends at the filesystem root. Nor does a repository
        // git finds but that has no work tree here (a bare one) need it. Only a definite
        // absence gets that advice.
        let no_git_entry = |dir: &Path| {
            matches!(dir.join(".git").symlink_metadata(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        };
        let no_tree = |reason| {
            if project_root.ancestors().all(no_git_entry)
                && UserGit::discovery(&env, project_root, &["--git-dir"]).is_err()
            {
                GitError::NotAWorkTree(reason)
            } else {
                GitError::Refused(reason)
            }
        };
        let out = UserGit::discovery(
            &env,
            project_root,
            &[
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
                "--show-toplevel",
            ],
        )
        .map_err(|e| {
            no_tree(format!(
                "{} is not inside a git work tree: {e}",
                project_root.display()
            ))
        })?;
        let lines: Vec<&str> = out.lines().collect();
        let [git_dir, common_dir, root] = lines[..] else {
            return Err(no_tree(format!(
                "{} is not inside a git work tree",
                project_root.display()
            )));
        };
        let repo = UserRepo {
            root: Path::new(root).canonicalize()?,
            git: UserGit::new(Path::new(git_dir).canonicalize()?, env),
            common_dir: Path::new(common_dir).canonicalize()?,
        };
        repo.refuse_unsupported()?;
        Ok(repo)
    }

    /// Ruling 40: partial clones, sparse checkouts and `core.autocrlf=true` are refused until
    /// tested. A repo with no commits is refused too, since nothing can be fed from it.
    fn refuse_unsupported(&self) -> Result<(), GitError> {
        let refuse = |what: &str| {
            Err(GitError::Refused(format!(
                "delegation does not support {what} yet ({})",
                self.root.display()
            )))
        };
        if self
            .git
            .rev_parse(&["--verify", "-q", "HEAD^{commit}"])
            .is_err()
        {
            let reason = format!(
                "{} has no commits yet; delegation needs a commit to start from",
                self.root.display()
            );
            // Only an unborn branch has no `HEAD` to resolve at all. A `HEAD` that
            // resolves to a commit git cannot read is damage, and a first commit is not
            // its cure.
            let unborn = self.git.rev_parse(&["--verify", "-q", "HEAD"]).is_err();
            return Err(if unborn {
                GitError::NoCommits(reason)
            } else {
                GitError::Refused(reason)
            });
        }
        let promisor = self
            .git
            .config_get_regexp(r"^remote\..*\.promisor$")?
            .iter()
            .any(|(_, _, v)| truthy(v));
        if self
            .git
            .config_get("extensions.partialClone", None)?
            .is_some()
            || promisor
        {
            return refuse("a partial clone");
        }
        if self
            .git
            .config_get("core.sparseCheckout", None)?
            .is_some_and(|v| truthy(&v))
        {
            return refuse("a sparse checkout");
        }
        if self
            .git
            .config_get("core.autocrlf", None)?
            .is_some_and(|v| truthy(&v))
        {
            return refuse("core.autocrlf=true");
        }
        Ok(())
    }

    /// The work tree root (`--show-toplevel`), canonical.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn git(&self) -> &UserGit {
        &self.git
    }

    /// The canonical `--git-common-dir`, shared by every linked worktree of the repo.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// The harness repo and landing lock key: the first 16 hex characters of the SHA-256 of
    /// the canonical `--git-common-dir` (Rulings 32 and 91).
    pub fn repo_hash(&self) -> String {
        short_hash(&self.common_dir)
    }

    /// The key for this work tree's `HEAD` in the harness repo: the same hash over the work
    /// tree's canonical path (Ruling 91).
    pub fn worktree_hash(&self) -> String {
        short_hash(&self.root)
    }

    /// The checked-out branch's symbolic ref, or the detached `HEAD`'s commit.
    pub fn branch(&self) -> Result<BranchState, GitError> {
        match self.git.symbolic_head()? {
            Some(r) => Ok(BranchState::Branch(r)),
            None => Ok(BranchState::Detached(self.head()?)),
        }
    }

    /// The commit at `HEAD`.
    pub fn head(&self) -> Result<GitSha, GitError> {
        let out = self.git.rev_parse(&["--verify", "HEAD^{commit}"])?;
        GitSha::parse(&out).map_err(|_| GitError::Output {
            argv: vec!["rev-parse".into(), "HEAD".into()],
            detail: out,
        })
    }

    /// The user's ignore sources: `info/exclude`, `core.excludesFile` (or git's default,
    /// `$XDG_CONFIG_HOME/git/ignore` or `~/.config/git/ignore`, when unset) and
    /// `core.ignorecase`, with `extra` empty. A config that cannot be read is an error, not
    /// "unset": dropping the user's ignore rules would capture files they ignore.
    pub fn ignore_sources(&self) -> Result<IgnoreSources, GitError> {
        let excludes_file = match self.git.config_get("core.excludesFile", Some("path"))? {
            Some(v) => Some(self.root.join(v)),
            None => self.default_excludes_file(),
        };
        let ignorecase = self
            .git
            .config_get("core.ignorecase", Some("bool"))?
            .is_some_and(|v| v == "true");
        Ok(IgnoreSources {
            info_exclude: vec![self.common_dir.join("info").join("exclude")],
            excludes_file,
            ignorecase,
            extra: Vec::new(),
        })
    }

    /// The attribute files that apply outside the tree: the repo's `info/attributes` and the
    /// user's `core.attributesFile` (or git's default, `$XDG_CONFIG_HOME/git/attributes` or
    /// `~/.config/git/attributes`). A config that cannot be read is an error.
    pub fn attribute_files(&self) -> Result<Vec<PathBuf>, GitError> {
        let mut files = vec![self.common_dir.join("info").join("attributes")];
        match self.git.config_get("core.attributesFile", Some("path"))? {
            Some(v) => files.push(self.root.join(v)),
            None => {
                let base = match self.git.env().xdg_config_home() {
                    Some(x) => Some(x.to_path_buf()),
                    None => self.git.env().home().map(|h| h.join(".config")),
                };
                files.extend(base.map(|b| b.join("git").join("attributes")));
            }
        }
        Ok(files)
    }

    fn default_excludes_file(&self) -> Option<PathBuf> {
        let base = match self.git.env().xdg_config_home() {
            Some(x) => x.to_path_buf(),
            None => self.git.env().home()?.join(".config"),
        };
        Some(base.join("git").join("ignore")).filter(|p| p.is_file())
    }

    /// Rule 4: the in-tree program paths of every command-valued git setting in effect for the
    /// repo (system, global and repo config), plus the known hook managers. Paths are relative
    /// to the root.
    ///
    /// A command is read conservatively, twice. First every word of it counts if it holds a
    /// `/` or names an existing in-tree path, as does the part after `=` in a word such as
    /// `--config=conf/x` and the value glued to a short option (`-Itools/inc`); so
    /// `python3 tools/clean.py %f` flags `tools/clean.py`. Then every run of path characters in
    /// the raw value counts the same way, so a script inside quotes
    /// (`sh -c 'python3 tools/a.py'`), after shell punctuation (`f() { ./tools/b.sh; }`) or
    /// after a `$(...)`, `${...}`, `$VAR` or backtick prefix
    /// (`$(git rev-parse --show-toplevel)/tools/d.sh`) is found too. A `-m a.b` module flags
    /// both `a/b.py` and `a/b`.
    ///
    /// A missed path would let a change to that program land unheld; a false one only asks
    /// for approval. A value that resolves outside the work tree, or a bare name found on
    /// `PATH`, is left out, because no merge can change it.
    ///
    /// A flagged directory stands for every path under it: some commands are caught only as
    /// the directory they `cd` into or glob (`cd tools && ./x.sh`, `tools/*.sh`), so the flag
    /// check must match by prefix. Known limit of rule 4: an indirect runner (`make`,
    /// `npm run`, `cargo run`) runs programs its own files name, which no scan of the setting
    /// can see.
    pub fn program_paths(&self) -> Result<Vec<(String, PathBuf)>, GitError> {
        let mut found = BTreeSet::new();
        for (_, key, value) in self.git.config_get_regexp(PROGRAM_SETTINGS)? {
            if key == "core.hookspath" {
                if let Some(rel) = self.in_tree(&value, true) {
                    found.insert((key, rel));
                }
                continue;
            }
            let command = if key == "core.fsmonitor" && (truthy(&value) || falsy(&value)) {
                None
            } else if key.starts_with("alias.") {
                // Only a `!` alias runs a program; any other names a git subcommand.
                value.strip_prefix('!')
            } else {
                Some(value.strip_prefix('!').unwrap_or(&value))
            };
            let Some(command) = command else { continue };
            // The word scan reads the command as a shell would; the raw scan finds paths that
            // quotes, `$(...)` or punctuation hide from it. Either one flags.
            let words: Vec<(String, bool)> = shell_words(command)
                .into_iter()
                .map(|w| (w, false))
                .chain(raw_path_runs(command))
                .collect();
            for (word, from_raw_prefix) in &words {
                for candidate in path_candidates(word) {
                    if let Some(rel) = self.in_tree(candidate, *from_raw_prefix) {
                        found.insert((key.clone(), rel));
                    }
                }
            }
            // `python -m a.b` runs `a/b.py` or the package `a/b/`; both are flagged, whether
            // or not the base has them, since a result could add either.
            for module in module_paths(words.iter().map(|(w, _)| w.as_str())) {
                if let Some(rel) = self.in_tree(&module, true) {
                    found.insert((key.clone(), rel));
                }
            }
        }
        for m in HOOK_MANAGERS {
            found.insert(("hook manager".to_owned(), PathBuf::from(m)));
        }
        Ok(found.into_iter().collect())
    }

    /// Resolves a setting's word against the work tree root (expanding `~/`) and returns it
    /// relative to the root, or `None` if it lies outside. A word without a `/` counts only if
    /// `force` is set or it names an existing in-tree path. The lexical form decides first, so
    /// an in-tree link that points out of the tree is still listed (a merge can change the
    /// link); the canonical form is tried after, to see through aliases such as `/tmp`.
    fn in_tree(&self, word: &str, force: bool) -> Option<PathBuf> {
        let expanded = match word.strip_prefix("~/") {
            Some(rest) => self.git.env().home()?.join(rest),
            None => PathBuf::from(word),
        };
        let abs = normalize(&self.root.join(&expanded));
        let rel = match abs.strip_prefix(&self.root) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => {
                let canonical = abs.canonicalize().ok()?;
                canonical.strip_prefix(&self.root).ok()?.to_path_buf()
            }
        };
        if rel.as_os_str().is_empty() {
            return None;
        }
        let pathlike =
            force || word.contains('/') || self.root.join(&rel).symlink_metadata().is_ok();
        pathlike.then_some(rel)
    }

    /// Ruling 48: of `paths`, those whose attributes at commit `source` (and in
    /// `info/attributes`) make git convert content (a `filter`, `ident` or
    /// `working-tree-encoding`, or `eol=crlf`), each with the attributes that did, such as
    /// `filter=lfs`. A snapshot passes the `HEAD` it fed, so a commit made since cannot change
    /// which paths keep their base.
    pub fn conversion_attrs(
        &self,
        paths: &[PathBuf],
        source: &GitSha,
    ) -> Result<BTreeMap<PathBuf, String>, GitError> {
        let mut found: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        for (path, attr, value) in self.git.check_attr(&CONVERSION_ATTRS, paths, source)? {
            if converts(&attr, &value) {
                found
                    .entry(path)
                    .or_default()
                    .push(format!("{attr}={value}"));
            }
        }
        Ok(found.into_iter().map(|(p, v)| (p, v.join(" "))).collect())
    }

    /// A [`ConversionChecker`] at commit `source`: Ruling 48 for paths not in that commit,
    /// such as a snapshot's new files, asked one at a time from one `check-attr --stdin`.
    pub fn conversion_checker(&self, source: &GitSha) -> Result<ConversionChecker, GitError> {
        Ok(ConversionChecker {
            attrs: self.git.attr_checker(&CONVERSION_ATTRS, source)?,
        })
    }
}

/// Whether attribute `attr` with `value` makes git convert content (Ruling 48).
pub(crate) fn converts(attr: &str, value: &str) -> bool {
    match attr {
        "eol" => value == "crlf",
        "text" => false,
        _ => value != "unspecified" && value != "unset",
    }
}

/// Answers Ruling 48's question for paths learnt one at a time, at one commit (see
/// [`UserRepo::conversion_checker`]).
pub struct ConversionChecker {
    pub(crate) attrs: crate::runner::AttrChecker,
}

impl ConversionChecker {
    /// The attributes that make git convert `path`'s content, such as `filter=git-crypt`, or
    /// `None` if it would be stored as it is.
    pub fn check(&mut self, path: &Path) -> Result<Option<String>, GitError> {
        let found: Vec<String> = self
            .attrs
            .check(path)?
            .into_iter()
            .filter(|(a, v)| converts(a, v))
            .map(|(a, v)| format!("{a}={v}"))
            .collect();
        Ok((!found.is_empty()).then(|| found.join(" ")))
    }
}

fn short_hash(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(path.as_os_str().as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn truthy(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "1" | ""
    )
}

fn falsy(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "false" | "no" | "off" | "0"
    )
}

/// Splits a shell command into words, honouring single and double quotes and backslashes.
/// It is a reading aid, not a shell: anything it gets wrong errs towards more words.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == c {
                        break;
                    }
                    word.push(q);
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// Characters a path, or an option holding one, may be made of in the raw scan.
fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || "._~/+@%=,:-".contains(c)
}

/// Every maximal run of path characters in `command`. A run right after `)`, `}`, `` ` `` or
/// `$` follows a substitution or variable (`$(git rev-parse --show-toplevel)/tools/x`,
/// `$HOME/x`), so everything up to and including its first `/` is dropped, and the rest is
/// marked as a path (`true`) even without a `/` of its own; a run after one with no `/` is
/// dropped.
fn raw_path_runs(command: &str) -> Vec<(String, bool)> {
    let mut runs = Vec::new();
    let mut prev = None;
    let mut chars = command.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if !is_path_char(c) {
            prev = Some(c);
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some(&(i, n)) = chars.peek() {
            if !is_path_char(n) {
                break;
            }
            end = i + n.len_utf8();
            chars.next();
        }
        let run = &command[start..end];
        if matches!(prev, Some(')' | '}' | '`' | '$')) {
            if let Some((_, rest)) = run.split_once('/')
                && !rest.is_empty()
            {
                runs.push((rest.to_owned(), true));
            }
        } else {
            runs.push((run.to_owned(), false));
        }
        prev = None;
    }
    runs
}

/// The parts of a command word that may name a program or script: the word itself, unless
/// it is an option; for a word holding `=` (`--config=conf/x`, `VAR=tools/x`), also the part
/// after each `=`, since a script's own name may hold one (`tools/clean=v2.py`); and for a
/// short option with its value glued on (`-Itools/inc`), the part after the option letter.
fn path_candidates(word: &str) -> Vec<&str> {
    let mut out = Vec::new();
    if word.starts_with('-') {
        if !word.starts_with("--") && !word.contains('=') {
            let mut chars = word.char_indices().skip(2);
            if let Some((i, _)) = chars.next() {
                out.push(&word[i..]);
            }
        }
    } else {
        out.push(word);
    }
    for (i, _) in word.match_indices('=') {
        let rhs = &word[i + 1..];
        if !rhs.is_empty() {
            out.push(rhs);
        }
    }
    out
}

/// For each `-m <module>` or `-m<module>` among `words`, the module's file and package paths
/// (`a.b` gives `a/b.py` and `a/b`). Only dotted names of word characters count.
fn module_paths<'a>(words: impl Iterator<Item = &'a str>) -> Vec<String> {
    let words: Vec<&str> = words.collect();
    let mut modules = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let module = match w.strip_prefix("-m") {
            Some("") => words.get(i + 1).copied(),
            Some(glued) => Some(glued),
            None => None,
        };
        let Some(module) = module else { continue };
        let valid = !module.starts_with('.')
            && module
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '.');
        if valid && !module.is_empty() {
            let path = module.replace('.', "/");
            modules.push(format!("{path}.py"));
            modules.push(path);
        }
    }
    modules
}

/// Removes `.` and resolves `..` lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}
