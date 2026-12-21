//! The user's repo, read only through [`UserGit`] plumbing that loads no work tree.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use fusor_protocol::journal::BranchState;
use fusor_protocol::task::GitSha;
use sha2::{Digest, Sha256};

use crate::runner::{self, GitError, UserEnv, UserGit};

mod edits;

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

/// A live root, with the identity found at discovery and any session-private history.
#[derive(Debug, Clone)]
pub struct UserRepo {
    root: PathBuf,
    git: UserGit,
    common_dir: PathBuf,
    identity: String,
    history: edits::History,
}

/// Only the first two sources may use private history. Discovery errors stay errors.
#[derive(Debug, Clone)]
pub(crate) enum SourceRepo {
    Plain,
    Unborn(UserRepo, String),
    Committed(UserRepo),
}

/// Classify the entire trusted root. Discovery that reaches another work tree
/// must not expand the walk or treat a subdirectory as independent of its repo.
pub(crate) fn classify(root: &Path, env: UserEnv) -> Result<SourceRepo, GitError> {
    let refused = || {
        GitError::Refused(format!(
            "cannot verify the Git metadata for {}",
            root.display()
        ))
    };
    let mut marker = false;
    for dir in root.ancestors() {
        match dir.join(".git").symlink_metadata() {
            Ok(m) if dir == root && (m.is_file() || m.is_dir()) => {
                marker = true;
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(refused()),
        }
    }
    let source = UserRepo::probe(root, env, |repo| {
        format!(
            "cannot verify HEAD as a commit or an unborn branch for a snapshot of {}",
            repo.root.display()
        )
    })?;
    match source.user() {
        None if !marker => Ok(source),
        Some(user) if marker && user.root() == root => Ok(source),
        _ => Err(refused()),
    }
}

/// Even a dangling .git link rules out a plain folder. A damaged bare repo
/// (including one with no HEAD) can be invisible to discovery. Two of its
/// three structural entries suffice for uncertainty.
fn no_git_metadata(dir: &Path) -> bool {
    let mut entries = 0;
    for name in [".git", "HEAD", "refs", "objects"] {
        match dir.join(name).symlink_metadata() {
            Ok(_) if name == ".git" => return false,
            Ok(_) => entries += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    entries < 2
}

impl SourceRepo {
    pub(crate) fn user(&self) -> Option<&UserRepo> {
        match self {
            Self::Plain => None,
            Self::Unborn(user, _) | Self::Committed(user) => Some(user),
        }
    }

    /// Resolve locations only. The bounded walk must distinguish a missing file
    /// from an unsafe one, even for the implicit XDG defaults.
    pub(crate) fn rules(
        &self,
        root: &Path,
        env: &UserEnv,
    ) -> Result<(IgnoreSources, Vec<PathBuf>), GitError> {
        let user = self.user();
        let get = |key: &str, ty: &str| match user {
            Some(repo) => repo.git.config_get(key, Some(ty)),
            None => env.folder_config(root, key, ty),
        };
        let info = |name: &str| user.map(|repo| repo.common_dir.join("info").join(name));
        let global = |key: &str, name: &str| -> Result<_, GitError> {
            Ok(match get(key, "path")? {
                Some(v) => Some(root.join(v)),
                None => default_rules(env, name),
            })
        };
        let mut attrs: Vec<_> = info("attributes").into_iter().collect();
        attrs.extend(global("core.attributesFile", "attributes")?);
        let rules = IgnoreSources {
            info_exclude: info("exclude").into_iter().collect(),
            excludes_file: global("core.excludesFile", "ignore")?,
            ignorecase: get("core.ignorecase", "bool")?.as_deref() == Some("true"),
            extra: Vec::new(),
        };
        Ok((rules, attrs))
    }
}

fn default_rules(env: &UserEnv, name: &str) -> Option<PathBuf> {
    let base = match env.xdg_config_home() {
        Some(x) => x.to_path_buf(),
        None => env.home()?.join(".config"),
    };
    Some(base.join("git").join(name))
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
        match Self::probe(project_root, env, Self::no_commits)? {
            SourceRepo::Committed(repo) => Ok(repo),
            SourceRepo::Unborn(repo, _) => Err(GitError::NoCommits(repo.no_commits())),
            SourceRepo::Plain => Err(GitError::NotAWorkTree(format!(
                "{} is not inside a git work tree",
                project_root.display()
            ))),
        }
    }

    fn probe(
        project_root: &Path,
        env: UserEnv,
        head_refusal: fn(&Self) -> String,
    ) -> Result<SourceRepo, GitError> {
        // Before discovery, whose `rev-parse --path-format` needs git 2.31, so an old git
        // gets the version message rather than "not a work tree".
        runner::require_git_version()?;
        let out = match UserGit::discovery(
            &env,
            project_root,
            &[
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
                "--show-toplevel",
            ],
        ) {
            Ok(out) => out,
            Err(e) => {
                let reason = format!(
                    "{} is not inside a git work tree: {e}",
                    project_root.display()
                );
                // Git's C-locale no-repository diagnosis only. A refusal, a failed
                // spawn, a signal or unreadable output cannot prove absence.
                let absent = matches!(&e, GitError::Failed { code: Some(128), stderr, .. }
                    if stderr.trim_end() == "fatal: not a git repository (or any of the parent directories): .git"
                    || (stderr.starts_with("fatal: not a git repository (or any parent up to mount point ")
                        && stderr.trim_end().ends_with("Stopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).")));
                if absent && project_root.ancestors().all(no_git_metadata) {
                    return Ok(SourceRepo::Plain);
                }
                return Err(GitError::Refused(reason));
            }
        };
        let lines: Vec<&str> = out.lines().collect();
        let [git_dir, common_dir, root] = lines[..] else {
            return Err(GitError::Refused(format!(
                "{} is not inside a git work tree",
                project_root.display()
            )));
        };
        let mut repo = UserRepo {
            root: Path::new(root).canonicalize()?,
            git: UserGit::new(Path::new(git_dir).canonicalize()?, env),
            common_dir: Path::new(common_dir).canonicalize()?,
            identity: String::new(),
            history: edits::History::Committed,
        };
        repo.identity = repo.directory_identity()?;
        repo.refuse_unsupported()?;
        match repo.git.rev_parse(&["--verify", "-q", "HEAD^{commit}"]) {
            Ok(id) if GitSha::parse(&id).is_ok() => Ok(SourceRepo::Committed(repo)),
            // Quiet verification can still emit config warnings. Exit 1 calls
            // for checking the symbolic branch and its missing target.
            Err(GitError::Failed { code: Some(1), .. }) => {
                let branch = repo
                    .git
                    .unborn_branch(&repo.common_dir)
                    .map_err(|_| GitError::Refused(head_refusal(&repo)))?;
                Ok(SourceRepo::Unborn(repo, branch))
            }
            _ => Err(GitError::Refused(head_refusal(&repo))),
        }
    }

    fn no_commits(&self) -> String {
        format!(
            "{} has no commits yet; delegation needs a commit to start from",
            self.root.display()
        )
    }

    /// Ruling 40: partial clones, sparse checkouts and `core.autocrlf=true` are refused until
    /// tested. These checks apply before the first commit too.
    fn refuse_unsupported(&self) -> Result<(), GitError> {
        let refuse = |what: &str| {
            Err(GitError::Refused(format!(
                "delegation does not support {what} yet ({})",
                self.root.display()
            )))
        };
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

    /// The checked-out branch, detached commit, or verified absence of history.
    pub fn branch(&self) -> Result<BranchState, GitError> {
        if let edits::History::Private { unborn, .. } = &self.history {
            return Ok(BranchState::Folder {
                identity: self.identity()?,
                unborn: unborn.clone(),
            });
        }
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
        if self.is_plain() {
            return Ok(SourceRepo::Plain.rules(&self.root, self.git.env())?.0);
        }
        let excludes_file = match self.git.config_get("core.excludesFile", Some("path"))? {
            Some(v) => Some(self.root.join(v)),
            // A missing default can appear while a landing is in progress.
            None => default_rules(self.git.env(), "ignore"),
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
        if self.is_plain() {
            return Ok(SourceRepo::Plain.rules(&self.root, self.git.env())?.1);
        }
        let mut files = vec![self.common_dir.join("info").join("attributes")];
        match self.git.config_get("core.attributesFile", Some("path"))? {
            Some(v) => files.push(self.root.join(v)),
            None => files.extend(default_rules(self.git.env(), "attributes")),
        }
        Ok(files)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn git(root: &Path, args: &[&str]) {
        let mut cmd = runner::base_command(root);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", root)
            .args(args);
        runner::run_checked(cmd, None).unwrap();
    }

    #[test]
    fn plain_folder_rules_include_personal_defaults_even_for_a_dangling_link() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let root = home.join("work");
        let defaults = home.join(".config/git");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(&defaults).unwrap();
        symlink("missing", defaults.join("ignore")).unwrap();
        let env = UserEnv::isolated(&home);
        let source = classify(&root, env.clone()).unwrap();
        assert!(matches!(source, SourceRepo::Plain));
        let (rules, attrs) = source.rules(&root, &env).unwrap();
        assert_eq!(rules.excludes_file, Some(defaults.join("ignore")));
        assert!(rules.info_exclude.is_empty());
        assert_eq!(attrs, [defaults.join("attributes")]);

        fs::write(
            home.join(".gitconfig"),
            "[core]\nexcludesFile = ~/exclude\nattributesFile = ~/attrs\nignorecase = true\n",
        )
        .unwrap();
        let (rules, attrs) = source.rules(&root, &env).unwrap();
        assert!(rules.ignorecase);
        assert_eq!(rules.excludes_file, Some(home.join("exclude")));
        assert_eq!(attrs, [home.join("attrs")]);
        // A quoted trailing newline is part of the pathname.
        fs::write(
            home.join(".gitconfig"),
            "[core]\nexcludesFile = \"~/exclude\\n\"\n",
        )
        .unwrap();
        let (rules, _) = source.rules(&root, &env).unwrap();
        assert_eq!(rules.excludes_file, Some(home.join("exclude\n")));
        fs::write(home.join(".gitconfig"), "[bad").unwrap();
        assert!(source.rules(&root, &env).is_err());
    }

    #[test]
    fn deprecation_warnings_do_not_change_discovery_or_hide_an_unborn_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = UserEnv::isolated(&root);
        git(&root, &["init", "-q", "-b", "main"]);
        // Git can warn about this global setting even in rev-parse --quiet.
        fs::write(root.join(".gitconfig"), "[core]\nfsyncObjectFiles = true\n").unwrap();
        assert!(matches!(
            classify(&root, env.clone()).unwrap(),
            SourceRepo::Unborn(_, branch) if branch == "refs/heads/main"
        ));
        let expected = format!(
            "{} has no commits yet; delegation needs a commit to start from",
            root.display()
        );
        assert!(matches!(
            UserRepo::discover_with(&root, env.clone()),
            Err(GitError::NoCommits(msg)) if msg == expected
        ));
        git(
            &root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "first",
            ],
        );
        let repo = UserRepo::discover_with(&root, env.clone()).unwrap();
        let SourceRepo::Committed(source) = classify(&root, env).unwrap() else {
            panic!("expected a committed checkout")
        };
        assert_eq!(repo.root(), root);
        assert_eq!(repo.head().unwrap(), source.head().unwrap());
    }

    #[test]
    fn snapshot_refusal_for_a_broken_head_does_not_recommend_a_first_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join(".git/refs/heads/main"), "a".repeat(40)).unwrap();
        let error = classify(&root, UserEnv::isolated(&root))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("snapshot") && error.contains("HEAD"),
            "{error}"
        );
        assert!(
            !error.contains("delegation") && !error.contains("no commits"),
            "{error}"
        );
    }

    #[test]
    fn unborn_requires_a_missing_branch_target_and_a_supported_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let classify_here = || classify(&root, UserEnv::isolated(&root));
        git(&root, &["init", "-q", "-b", "main"]);
        let SourceRepo::Unborn(repo, branch) = classify_here().unwrap() else {
            panic!()
        };
        assert_eq!(branch, "refs/heads/main");
        assert_eq!(repo.root(), root);
        git(&root, &["config", "core.sparseCheckout", "true"]);
        assert!(classify_here().is_err());
        git(&root, &["config", "--unset", "core.sparseCheckout"]);
        for value in ["invalid", "ref: refs/heads/missing", &"a".repeat(40)] {
            fs::write(root.join(".git/refs/heads/main"), value).unwrap();
            assert!(classify_here().is_err(), "{value}");
        }
        fs::remove_file(root.join(".git/refs/heads/main")).unwrap();
        for value in [
            "ref: refs/tags/unknown",
            "ref: refs/heads/x..y",
            &"b".repeat(40),
        ] {
            fs::write(root.join(".git/HEAD"), value).unwrap();
            assert!(classify_here().is_err(), "{value}");
        }
    }

    #[test]
    fn refusal_or_damage_does_not_turn_a_repository_into_a_plain_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let classify_here = || classify(&root, UserEnv::isolated(&root));
        symlink("missing", root.join(".git")).unwrap();
        assert!(classify_here().is_err());
        fs::remove_file(root.join(".git")).unwrap();
        git(&root, &["init", "-q", "--bare"]);
        assert!(classify_here().is_err());
        fs::remove_file(root.join("HEAD")).unwrap();
        assert!(classify_here().is_err());
        assert!(matches!(
            UserRepo::discover_with(&root, UserEnv::isolated(&root)),
            Err(GitError::Refused(_))
        ));
    }
}
