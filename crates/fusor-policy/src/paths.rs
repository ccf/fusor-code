//! Secret paths, protected paths and path resolution.
//!
//! Comparisons ignore ASCII case, because the default macOS file system does: `~/.SSH/id_rsa`
//! is the same file as `~/.ssh/id_rsa`.

use std::path::{Component, Path, PathBuf};

use globset::GlobBuilder;

/// Directories under home whose contents are secret. `.config/fusor` holds fusor's own
/// provider key file.
const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".config/gcloud", ".config/fusor"];
/// Files under home that are secret.
const SECRET_FILES: &[&str] = &[
    ".kube/config",
    ".docker/config.json",
    ".netrc",
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".config/gh/hosts.yml",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
];
/// Secret files in Fusor's directory (`~/.fusor`, or `FUSOR_HOME`) include the trust file,
/// the provider keys `fusor setup` stores, and the ChatGPT sign-in's token file and its temporary.
const FUSOR_SECRET_FILES: &[&str] = &[
    "trust.json",
    "credentials.json",
    "credentials.json.bad",
    "chatgpt-auth.json",
    "chatgpt-auth.json.tmp",
];
/// Files under `/proc/<pid>/` that expose a process's environment, memory or arguments.
const PROC_SECRETS: &[&str] = &["environ", "mem", "cmdline"];
/// `.env.*` files that hold no secrets by convention.
const ENV_EXCEPTIONS: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// Directories whose contents Edit and Write never change without asking.
const PROTECTED_DIRS: &[&str] = &[
    ".git",
    ".vscode",
    ".idea",
    ".husky",
    ".githooks",
    ".cargo",
    ".devcontainer",
    ".yarn",
    ".mvn",
    ".claude",
    ".fusor",
];
/// Files Edit and Write never change without asking, at any depth.
const PROTECTED_FILES: &[&str] = &[
    // The session's ignore list (Ruling S12): a write could un-list a path for later
    // sessions or list one to hide it.
    ".fusorignore",
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_aliases",
    ".bash_logout",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".profile",
    ".envrc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnp.cjs",
    ".pnp.loader.mjs",
    ".pnpmfile.cjs",
    "bunfig.toml",
    ".bunfig.toml",
    ".bazelrc",
    ".bazelversion",
    ".bazeliskrc",
    ".pre-commit-config.yaml",
    "lefthook.yml",
    "lefthook.yaml",
    "lefthook.json",
    "lefthook.toml",
    ".lefthook.yml",
    ".lefthook.yaml",
    ".lefthook.json",
    ".lefthook.toml",
    "lefthook-local.yml",
    "lefthook-local.yaml",
    ".lefthook-local.yml",
    ".lefthook-local.yaml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    ".devcontainer.json",
    ".ripgreprc",
    "pyrightconfig.json",
    ".mcp.json",
    ".claude.json",
    "remote-settings.json",
];

/// `s` folded at least as widely as the default macOS file system (APFS) opens names: in
/// NFKC, fully case-folded (CaseFolding.txt statuses C and F) and in NFKC again. So `ß`
/// and `ẞ` are `ss`, the `ﬁ` ligature is `fi`, `ﬆ` is `st`, the long s is `s`, the Kelvin
/// sign is `k`, the Greek question mark is `;`, and a precomposed letter equals its
/// decomposed form. NFKC also folds names APFS keeps apart (fullwidth letters), which only
/// matters where matching more denies more. An ASCII string folds to its ASCII lowercase.
pub fn fold(s: &str) -> String {
    // NFKC leaves ASCII as it is and the full case fold of ASCII is its lowercase, so an
    // ASCII string skips the normalisation (a test pins the two paths together).
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    fold_unicode(s)
}

fn fold_unicode(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let compat: String = s.nfkc().collect();
    caseless::default_case_fold_str(&compat).nfkc().collect()
}

/// The full case fold alone, as names were compared before [`fold`]. Exemptions use only
/// this narrow form.
pub(crate) fn case_fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    caseless::default_case_fold_str(s)
}

/// The forms of `s` a check that denies compares in (`FOLDS`), each once, the narrow case
/// fold first and the wide [`fold`] last: an ASCII string has one, its ASCII lowercase, since
/// every fold gives that. A name that matches in any form is caught.
pub fn fold_forms(s: &str) -> Vec<String> {
    if s.is_ascii() {
        return vec![s.to_ascii_lowercase()];
    }
    let (narrow, wide) = (case_fold(s), fold_unicode(s));
    if narrow == wide {
        vec![narrow]
    } else {
        vec![narrow, wide]
    }
}

/// The folds a check over `paths` needs: one when every path is ASCII (every fold gives
/// the same string), otherwise [`FOLDS`].
pub(crate) fn folds_for(paths: &[&Path]) -> &'static [Fold] {
    if paths
        .iter()
        .all(|p| p.as_os_str().as_encoded_bytes().is_ascii())
    {
        &FOLDS[..1]
    } else {
        &FOLDS
    }
}

/// A way to fold names for comparison.
pub(crate) type Fold = fn(&str) -> String;

/// The forms a check that denies or asks compares names in; a name that matches in either
/// is caught. [`fold`] alone would miss names the case fold catches: NFKC composes
/// `id_rsa` and a combining grave into `id_rsà`, and turns a fullwidth solidus into `/`.
pub(crate) const FOLDS: [Fold; 2] = [case_fold, fold];

/// `p` with `f` applied to it.
pub(crate) fn fold_path(p: &Path, f: Fold) -> PathBuf {
    PathBuf::from(f(&p.to_string_lossy()))
}

/// Whether `p` is a secret every tool is denied: credentials under home, Fusor's trust
/// and credentials files under `fusor_dir`, and `.env` files other than the example, sample and template.
/// `p` is compared lexically after removing `.` and `..`.
pub fn is_secret_path(p: &Path, home: &Path, fusor_dir: &Path) -> bool {
    let p = normalize(p);
    p.components()
        .any(|c| is_env_name(&c.as_os_str().to_string_lossy()))
        || folds_for(&[&p, home, fusor_dir])
            .iter()
            .any(|&f| secret_path_in(&p, home, fusor_dir, f))
}

/// Whether `p` (normalized) is a secret under home or in Fusor's directory, compared in `f`.
fn secret_path_in(p: &Path, home: &Path, fusor_dir: &Path, f: Fold) -> bool {
    let p = fold_path(p, f);
    let home = fold_path(&normalize(home), f);
    if SECRET_DIRS.iter().any(|d| p.starts_with(home.join(d))) {
        return true;
    }
    if SECRET_FILES.iter().any(|f| p == home.join(f)) {
        return true;
    }
    let fusor_dir = fold_path(&normalize(fusor_dir), f);
    if FUSOR_SECRET_FILES.iter().any(|n| p == fusor_dir.join(n)) {
        return true;
    }
    p.starts_with("/proc")
        && p.file_name()
            .is_some_and(|n| PROC_SECRETS.contains(&n.to_string_lossy().as_ref()))
}

/// The fixed secret paths under `home` that [`is_secret_path`] denies, as written: its
/// secret directories and files. The sandbox denies each whole (Ruling S16), with no walk.
pub fn home_secret_paths(home: &Path) -> Vec<PathBuf> {
    SECRET_DIRS
        .iter()
        .chain(SECRET_FILES)
        .map(|s| home.join(s))
        .collect()
}

/// Whether `name` is `.env` or `.env.*` in either form ([`FOLDS`]), and not one of the
/// exceptions in the narrow form ([`case_fold`]), so a look-alike such as a fullwidth
/// `.env.ｅxample` stays secret.
pub fn is_env_name(name: &str) -> bool {
    // An ASCII name folds to its lowercase, which starts with `.env` only after a `.`.
    if name.is_ascii() && !name.starts_with('.') {
        return false;
    }
    let forms = fold_forms(name);
    let env = forms.iter().any(|n| n == ".env" || n.starts_with(".env."));
    env && !ENV_EXCEPTIONS.contains(&forms[0].as_str())
}

/// Whether `dir` is, or is an ancestor of, a secret under home, a Fusor secret file or a
/// `/proc` secret, so a recursive reader given `dir` reaches it. `.env` files are left
/// out: every directory may hold one.
pub(crate) fn holds_secret(dir: &Path, home: &Path, fusor_dir: &Path) -> bool {
    folds_for(&[dir, home, fusor_dir])
        .iter()
        .any(|&f| holds_secret_in(dir, home, fusor_dir, f))
}

fn holds_secret_in(dir: &Path, home: &Path, fusor_dir: &Path, f: Fold) -> bool {
    let dir = fold_path(&normalize(dir), f);
    let home = fold_path(&normalize(home), f);
    if dir.starts_with("/proc") || Path::new("/proc").starts_with(&dir) {
        return true;
    }
    SECRET_DIRS
        .iter()
        .chain(SECRET_FILES)
        .map(|s| home.join(s))
        .chain(
            FUSOR_SECRET_FILES
                .iter()
                .map(|n| fold_path(&normalize(fusor_dir), f).join(n)),
        )
        .any(|secret| secret.starts_with(&dir))
}

/// Whether a glob such as `~/.ss*/id_rsa` (already resolved to an absolute pattern) could
/// name a secret path. Bash globs do not match a leading dot unless the pattern has one.
pub(crate) fn glob_may_hit_secret(pattern: &Path, home: &Path, fusor_dir: &Path) -> bool {
    let comps: Vec<String> = normalize(pattern)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // The literal prefix before the first glob component.
    let literal: PathBuf = comps.iter().take_while(|c| !has_glob(c)).collect();
    if is_secret_path(&literal, home, fusor_dir) {
        return true;
    }
    let home = normalize(home);
    let comps_of = |p: PathBuf| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    let dirs = SECRET_DIRS.iter().map(|d| (comps_of(home.join(d)), true));
    let files = SECRET_FILES
        .iter()
        .map(|f| home.join(f))
        .chain(
            FUSOR_SECRET_FILES
                .iter()
                .map(|n| normalize(fusor_dir).join(n)),
        )
        .map(|f| (comps_of(f), false));
    for (target, is_dir) in dirs.chain(files) {
        // `**` can reach anything below the components before it.
        if let Some(k) = comps.iter().position(|c| c == "**")
            && k <= target.len()
            && comps[..k]
                .iter()
                .zip(&target)
                .all(|(p, t)| component_matches(p, t))
        {
            return true;
        }
        let long_enough = if is_dir {
            comps.len() >= target.len()
        } else {
            comps.len() == target.len()
        };
        if long_enough
            && target
                .iter()
                .zip(&comps)
                .all(|(t, p)| component_matches(p, t))
        {
            return true;
        }
    }
    if comps.get(1).is_some_and(|c| component_matches(c, "proc"))
        && comps
            .last()
            .is_some_and(|last| PROC_SECRETS.iter().any(|n| component_matches(last, n)))
    {
        return true;
    }
    comps.last().is_some_and(|last| {
        [".env", ".env.local", ".env.production"]
            .iter()
            .any(|n| component_matches(last, n))
    })
}

pub(crate) fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// One path component of a word Bash may glob-expand, read for the `.fusorignore` check.
///
/// The parse does not keep which characters of a word were quoted, so a component is
/// read two ways. The exact reading is Bash's own when every character is unquoted. The
/// broad reading also lets any `[` be quoted text (a literal `[`) or open a bracket
/// expression closed by any `]` at least two characters later, whose members may be any
/// of the characters between, any range between, or anything after a negation or with a
/// class, so it holds every reading quoting could give. Both ignore case, a negated
/// expression matches when any case of the character is outside it, and an expression
/// holding a POSIX, equivalence or collating class (`[[:alpha:]]`) matches any one
/// character. A backslash is literal text: Bash already removed every unquoted one.
pub(crate) struct ComponentGlob {
    chars: Vec<char>,
    /// For each `[`, the bracket expression it opens in the exact reading.
    brackets: Vec<Option<(usize, Bracket)>>,
    /// Every `]`, in order: in the broad reading a `[` may close on any of them.
    closers: Vec<usize>,
    /// How many characters lead the pattern before its first `*`, `?` or `[`, and end it
    /// after its last `*`, `?`, `[` or `]`: literal text in every reading, which a name
    /// must start and end with.
    prefix: usize,
    suffix: usize,
    /// Buffers kept from one name to the next.
    scratch: Scratch,
}

#[derive(Default)]
struct Scratch {
    name: Vec<char>,
    cur: Vec<usize>,
    next: Vec<usize>,
    /// The generation in which each pattern position was last put in `next`.
    mark: Vec<u32>,
    generation: u32,
}

/// A bracket expression's members, inclusive ranges, in the exact reading.
#[derive(Clone)]
struct Bracket {
    negated: bool,
    /// It holds a class the policy does not read: it matches any one character.
    any: bool,
    members: Vec<(char, char)>,
}

impl Bracket {
    fn matches(&self, ch: char) -> bool {
        if self.any {
            return true;
        }
        let cases = [
            ch,
            ch.to_lowercase().next().unwrap_or(ch),
            ch.to_uppercase().next().unwrap_or(ch),
        ];
        cases.iter().any(|f| {
            self.members
                .iter()
                .any(|&(a, b)| a.min(b) <= *f && *f <= a.max(b))
                != self.negated
        })
    }
}

/// The bracket expression the `[` at `start` opens as Bash reads it unquoted, with the
/// index of its closing `]`, or `None` when it is not closed and the `[` is literal.
fn bash_bracket(p: &[char], start: usize) -> Option<(usize, Bracket)> {
    let mut i = start + 1;
    let negated = matches!(p.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut b = Bracket {
        negated,
        any: false,
        members: Vec::new(),
    };
    let mut first = true;
    loop {
        let c = *p.get(i)?;
        if c == ']' && !first {
            return Some((i, b));
        }
        first = false;
        if c == '['
            && let Some(&kind @ (':' | '=' | '.')) = p.get(i + 1)
            && let Some(end) =
                (i + 2..p.len().saturating_sub(1)).find(|&e| p[e] == kind && p[e + 1] == ']')
        {
            b.any = true;
            i = end + 2;
            continue;
        }
        if p.get(i + 1) == Some(&'-')
            && let Some(&hi) = p.get(i + 2)
            && hi != ']'
        {
            b.members.push((c, hi));
            i += 3;
        } else {
            b.members.push((c, c));
            i += 1;
        }
    }
}

/// In the broad reading, where the earliest bracket expression the `[` at `open` may open
/// can first hold `ch` as a member: the index its member ends at, or `None` when no
/// reading of the text after the `[` holds it. Any member a later `[` reads is also text
/// after this one, so this one's scan finds it, except a negation: the expression a later
/// `[!` or `[^` opens holds characters it does not name. So a `[` followed by `!` or `^`,
/// at `open` or later, or a POSIX, equivalence or collating class, may hold any
/// character; otherwise a member is a character in either case or a range around it.
/// Charges one step per character read, and `None` once `work` passes `limit`.
fn broad_member(
    p: &[char],
    open: usize,
    ch: char,
    work: &mut usize,
    limit: usize,
) -> Option<Option<usize>> {
    if matches!(p.get(open + 1), Some('!' | '^')) {
        return Some(Some(open + 1));
    }
    let cases = [
        ch,
        ch.to_lowercase().next().unwrap_or(ch),
        ch.to_uppercase().next().unwrap_or(ch),
    ];
    for k in open + 1..p.len() {
        *work = work.saturating_add(1);
        if *work > limit {
            return None;
        }
        let c = p[k];
        if same_letter(c, ch) {
            return Some(Some(k));
        }
        if c == '[' && matches!(p.get(k + 1), Some(':' | '=' | '.' | '!' | '^')) {
            return Some(Some(k + 1));
        }
        if c == '-'
            && k > open + 1
            && let Some(&hi) = p.get(k + 1)
        {
            let lo = p[k - 1];
            if cases.iter().any(|f| lo.min(hi) <= *f && *f <= lo.max(hi)) {
                return Some(Some(k + 1));
            }
        }
    }
    Some(None)
}

fn same_letter(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

impl ComponentGlob {
    pub(crate) fn new(s: &str) -> ComponentGlob {
        let chars: Vec<char> = s.chars().collect();
        let brackets = (0..chars.len())
            .map(|i| (chars[i] == '[').then(|| bash_bracket(&chars, i)).flatten())
            .collect();
        let closers = (0..chars.len()).filter(|&i| chars[i] == ']').collect();
        let prefix = chars
            .iter()
            .position(|c| matches!(c, '*' | '?' | '['))
            .unwrap_or(chars.len());
        // With no wildcard the whole component is the prefix.
        let suffix = if prefix == chars.len() {
            0
        } else {
            chars
                .iter()
                .rev()
                .position(|c| matches!(c, '*' | '?' | '[' | ']'))
                .unwrap_or(0)
        };
        ComponentGlob {
            chars,
            brackets,
            closers,
            prefix,
            suffix,
            scratch: Scratch::default(),
        }
    }

    /// Whether some reading has a wildcard: a `*`, a `?`, or a `[` with a `]` at least two
    /// characters later. Otherwise the component names only itself: `[`, `a[b` and `[]`
    /// are literal in every reading.
    pub(crate) fn is_pattern(&self) -> bool {
        let p = &self.chars;
        p.iter().any(|c| matches!(c, '*' | '?'))
            || p.iter()
                .enumerate()
                .any(|(i, c)| *c == '[' && p.iter().skip(i + 2).any(|c| *c == ']'))
    }

    /// Whether it has a `[`: otherwise every reading is the exact one.
    pub(crate) fn has_bracket(&self) -> bool {
        self.chars.contains(&'[')
    }

    /// Whether `name` matches in the exact reading, or with `broad`, in some reading.
    #[cfg(test)]
    pub(crate) fn matches(&mut self, name: &str, broad: bool) -> bool {
        self.matches_within(name, broad, &mut 0, usize::MAX)
            .expect("no bound")
    }

    /// [`Self::matches`], adding the steps it takes to `work`: one per character of the
    /// literal prefix and suffix compared, and then, for each character of `name`, one,
    /// plus one per state reached, per state put in the next set and per `]` a broad `[`
    /// may close on. A name that does not start and end with the literal text is turned
    /// away before the states run. `None` once `work` passes `limit`.
    pub(crate) fn matches_within(
        &mut self,
        name: &str,
        broad: bool,
        work: &mut usize,
        limit: usize,
    ) -> Option<bool> {
        let charge = |work: &mut usize, steps: usize| {
            *work = work.saturating_add(steps);
            (*work <= limit).then_some(())
        };
        let p = &self.chars;
        let n = p.len();
        let sc = &mut self.scratch;
        sc.name.clear();
        sc.name.extend(name.chars());
        let name = &sc.name;
        charge(work, 1)?;
        if name.len() < self.prefix + self.suffix {
            return Some(false);
        }
        // Literal text in every reading, compared before any state is built.
        for k in 0..self.prefix {
            charge(work, 1)?;
            if !same_letter(p[k], name[k]) {
                return Some(false);
            }
        }
        for k in 1..=self.suffix {
            charge(work, 1)?;
            if !same_letter(p[n - k], name[name.len() - k]) {
                return Some(false);
            }
        }
        if sc.mark.len() != n + 1 {
            sc.mark = vec![0; n + 1];
            sc.generation = 0;
        }
        // Puts `pos` in the next set once per character, with each `*` there also skipped.
        let add = |sc_next: &mut Vec<usize>,
                   mark: &mut [u32],
                   generation: u32,
                   work: &mut usize,
                   mut pos: usize|
         -> Option<()> {
            loop {
                charge(work, 1)?;
                if mark[pos] == generation {
                    return Some(());
                }
                mark[pos] = generation;
                sc_next.push(pos);
                if pos < n && p[pos] == '*' {
                    pos += 1;
                } else {
                    return Some(());
                }
            }
        };
        let next_generation = |sc: &mut Scratch| {
            sc.generation = sc.generation.wrapping_add(1);
            if sc.generation == 0 {
                sc.mark.fill(0);
                sc.generation = 1;
            }
            sc.generation
        };
        // The prefix is literal, so the states after it are its end alone.
        let generation = next_generation(sc);
        sc.cur.clear();
        add(&mut sc.cur, &mut sc.mark, generation, work, self.prefix)?;
        for k in self.prefix..sc.name.len() {
            let ch = sc.name[k];
            charge(work, 1)?;
            let generation = next_generation(sc);
            sc.next.clear();
            // The first `[` a broad state is at: it may close on any later `]`, and so may
            // every later one, so the closers are added once, from the first.
            let mut broad_open: Option<usize> = None;
            for c in 0..sc.cur.len() {
                let i = sc.cur[c];
                charge(work, 1)?;
                if i == n {
                    continue;
                }
                let to = match p[i] {
                    '*' => Some(i),
                    '?' => Some(i + 1),
                    '[' if broad => {
                        broad_open = Some(broad_open.map_or(i, |o| o.min(i)));
                        (ch == '[').then_some(i + 1)
                    }
                    '[' => match &self.brackets[i] {
                        Some((end, b)) => {
                            charge(work, b.members.len())?;
                            b.matches(ch).then_some(end + 1)
                        }
                        None => (ch == '[').then_some(i + 1),
                    },
                    c => same_letter(c, ch).then_some(i + 1),
                };
                if let Some(to) = to {
                    add(&mut sc.next, &mut sc.mark, generation, work, to)?;
                }
            }
            if let Some(open) = broad_open
                && let Some(member) = broad_member(p, open, ch, work, limit)?
            {
                // Every `]` after the member may close the expression.
                let from = self.closers.partition_point(|&j| j <= member);
                for &j in &self.closers[from..] {
                    add(&mut sc.next, &mut sc.mark, generation, work, j + 1)?;
                }
            }
            if sc.next.is_empty() {
                return Some(false);
            }
            std::mem::swap(&mut sc.cur, &mut sc.next);
        }
        charge(work, sc.cur.len())?;
        Some(sc.cur.contains(&n))
    }
}

/// Whether the path component `pattern`, as Bash globs it, may match `name`: read by
/// [`ComponentGlob`] in its broad reading, so a POSIX class matches as the shell matches
/// it (`.e[[:lower:]]v` is `.env`) and every way quoting could read a `[` is held, in
/// either fold of both. A leading dot is matched only by a leading dot, as Bash globs.
fn component_matches(pattern: &str, name: &str) -> bool {
    if !has_glob(pattern) {
        let names = fold_forms(name);
        return fold_forms(pattern).iter().any(|p| names.contains(p));
    }
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    let names = fold_forms(name);
    fold_forms(pattern).iter().any(|p| {
        let mut glob = ComponentGlob::new(p);
        names.iter().any(|n| {
            glob.matches_within(n, true, &mut 0, usize::MAX)
                .unwrap_or(true)
        })
    })
}

/// Whether Edit and Write must ask before changing `p`: a protected directory or file name
/// at any depth below the project root (or anywhere in the path outside it), or anything
/// under `fusor_dir`.
pub(crate) fn is_protected_path(p: &Path, project_root: &Path, fusor_dir: &Path) -> bool {
    folds_for(&[p, project_root, fusor_dir])
        .iter()
        .any(|&f| protected_path_in(p, project_root, fusor_dir, f))
}

fn protected_path_in(p: &Path, project_root: &Path, fusor_dir: &Path, f: Fold) -> bool {
    let p = fold_path(&normalize(p), f);
    if p.starts_with(fold_path(&normalize(fusor_dir), f)) {
        return true;
    }
    let root = fold_path(&normalize(project_root), f);
    let rel = p.strip_prefix(&root).unwrap_or(&p);
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    dirs_protected(&comps) || comps.last().is_some_and(|f| protected_file(f))
}

/// Whether folded path components hold a protected directory, or `.config/git`.
fn dirs_protected(comps: &[String]) -> bool {
    comps.iter().any(|c| PROTECTED_DIRS.contains(&c.as_str()))
        || comps.windows(2).any(|w| w[0] == ".config" && w[1] == "git")
}

/// Whether a folded last component is a protected file name.
fn protected_file(f: &str) -> bool {
    PROTECTED_FILES.contains(&f) || f.starts_with(".lefthook") || f.starts_with("lefthook")
}

/// Whether writing `f` (one form of a path) changes a protected path by its names alone:
/// [`is_protected_path`] against any of `roots` and `fusor_dirs`, or a `core.hooksPath`
/// directory (`hooks`) at or above it.
pub(crate) fn names_protected(
    f: &Path,
    roots: &[PathBuf],
    fusor_dirs: &[PathBuf],
    hooks: &[PathBuf],
) -> bool {
    #[cfg(test)]
    WHOLE_NAME_CHECKS.with(|c| c.set(c.get() + 1));
    roots
        .iter()
        .any(|r| fusor_dirs.iter().any(|d| is_protected_path(f, r, d)))
        || hooks.iter().any(|h| {
            FOLDS
                .iter()
                .any(|&g| fold_path(f, g).starts_with(fold_path(h, g)))
        })
}

/// [`names_protected`] of every entry of one directory, read once from the directory's
/// path, so an entry is judged by its own name alone, whatever the directory's depth
/// (Task 12b review round 2). Only for ASCII paths, which every fold folds component by
/// component to their ASCII lowercase.
pub(crate) struct NamesBelow {
    /// Some path above decides: every entry is protected.
    all: bool,
    /// What each root and Fusor directory pair says of an entry.
    pairs: Vec<NamesPair>,
    /// The names of hooks directories directly in it, lowercased.
    hooks: Vec<String>,
}

struct NamesPair {
    /// The Fusor directory's name, when it sits directly in the directory.
    fusor: Option<String>,
    /// The root's name, when it sits directly in the directory: the entry is the root
    /// itself, and no name below the root is in its path.
    root: Option<String>,
    /// The directory's components below the root (or all of them) hold a protected one.
    dirs: bool,
    /// Its last component below the root is `.config`.
    in_config: bool,
}

impl NamesBelow {
    /// `None` when a path is not ASCII: each entry is then checked in full.
    pub(crate) fn new(
        dir: &Path,
        roots: &[PathBuf],
        fusor_dirs: &[PathBuf],
        hooks: &[PathBuf],
    ) -> Option<Self> {
        let ascii = |p: &Path| p.as_os_str().as_encoded_bytes().is_ascii();
        if !std::iter::once(dir)
            .chain(
                roots
                    .iter()
                    .chain(fusor_dirs)
                    .chain(hooks)
                    .map(PathBuf::as_path),
            )
            .all(ascii)
        {
            return None;
        }
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_ascii_lowercase());
        let d = lower(&normalize(dir));
        let name_in_d = |p: &Path| {
            (p.parent() == Some(d.as_path()))
                .then(|| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .flatten()
        };
        let mut all = false;
        let mut pairs = Vec::new();
        for r in roots {
            for fd in fusor_dirs {
                let fd = lower(&normalize(fd));
                let r = lower(&normalize(r));
                all |= d.starts_with(&fd);
                let (rel, root) = match d.strip_prefix(&r) {
                    Ok(rel) => (rel.to_path_buf(), None),
                    Err(_) => (d.clone(), name_in_d(&r)),
                };
                let comps: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                pairs.push(NamesPair {
                    fusor: name_in_d(&fd),
                    root,
                    dirs: dirs_protected(&comps),
                    in_config: comps.last().is_some_and(|c| c == ".config"),
                });
            }
        }
        let mut hook_names = Vec::new();
        for h in hooks {
            let h = lower(h);
            all |= d.starts_with(&h);
            hook_names.extend(name_in_d(&h));
        }
        Some(Self {
            all,
            pairs,
            hooks: hook_names,
        })
    }

    /// [`names_protected`] of the entry `name`; `None` when the name is not ASCII.
    pub(crate) fn protects(&self, name: &std::ffi::OsStr) -> Option<bool> {
        if self.all {
            return Some(true);
        }
        let n = name.to_str().filter(|n| n.is_ascii())?.to_ascii_lowercase();
        Some(
            self.hooks.contains(&n)
                || self.pairs.iter().any(|p| {
                    p.fusor.as_ref() == Some(&n)
                        || (p.root.as_ref() != Some(&n)
                            && (p.dirs
                                || (p.in_config && n == "git")
                                || PROTECTED_DIRS.contains(&n.as_str())
                                || protected_file(&n)))
                }),
        )
    }
}

/// `p` without `.` and `..` components. `..` at the root stays at the root.
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !p.is_absolute() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `~`, `~/x`, `$HOME` and `${HOME}` with home substituted, if `s` starts with one of them.
/// `~user` counts as home too, since the user may be the current one.
pub(crate) fn expand_home(s: &str, home: &Path) -> Option<String> {
    let home = home.to_string_lossy();
    if let Some(rest) = s.strip_prefix('~') {
        let (user, tail) = match rest.split_once('/') {
            Some((user, tail)) => (user, Some(tail)),
            None => (rest, None),
        };
        // `~+` and `~-` are directories, not homes.
        if user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            && !user.starts_with('-')
        {
            return Some(match tail {
                Some(tail) => format!("{home}/{tail}"),
                None => home.into_owned(),
            });
        }
        return None;
    }
    for prefix in ["$HOME/", "${HOME}/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return Some(format!("{home}/{rest}"));
        }
    }
    matches!(s, "$HOME" | "${HOME}").then(|| home.into_owned())
}

/// The absolute paths a path argument may name: as written against `cwd`, and with a
/// leading `~` or `$HOME` expanded.
/// The paths are joined but not normalized, so `forms` can resolve `link/..` as the file
/// system does.
pub(crate) fn resolve(s: &str, cwd: &Path, home: &Path) -> Vec<PathBuf> {
    let mut out = vec![cwd.join(s)];
    if let Some(expanded) = expand_home(s, home) {
        let p = cwd.join(expanded);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `p` read lexically (`.` and `..` removed) and, when it differs, `p` as the file system
/// resolves it, symlinks included, so `/tmp/x` on macOS also reads as `/private/tmp/x` and a
/// dangling link reads as its target. `p` should be given as written, before
/// normalizing: `link/../x` goes through `link`. Link targets with `..` are followed.
pub(crate) fn forms(p: &Path) -> Vec<PathBuf> {
    let lexical = normalize(p);
    let mut out = vec![lexical.clone()];
    if let Some(real) = walk_links(p).real
        && real != lexical
    {
        out.push(real);
    }
    out
}

/// Whether `p` passes through a symlink that cannot be resolved safely: a loop, one that
/// cannot be read, or one whose target has a `..` segment. Such a path is treated as
/// outside the project and protected.
pub(crate) fn has_unresolved_link(p: &Path) -> bool {
    let walk = walk_links(p);
    walk.real.is_none() || walk.parent_target
}

/// Whether `p` passes through a symlink loop or a link that cannot be read, so where it
/// leads is unknown.
pub(crate) fn has_broken_link(p: &Path) -> bool {
    walk_links(p).real.is_none()
}

/// The absolute path `p` with its links resolved one component at a time as the kernel
/// would, so a `..` after a link goes to the link target's parent; components that do not
/// exist are kept as written. `None` for a link loop or a link that cannot be read.
pub fn resolve_links(p: &Path) -> Option<PathBuf> {
    walk_links(p).real
}

#[cfg(test)]
thread_local! {
    /// The file-system calls this thread's path checks have made, so a test can pin what
    /// a check costs without timing it.
    pub(crate) static FS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The whole paths [`names_protected`] has read, whose cost grows with their length.
    pub(crate) static WHOLE_NAME_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// The path components this thread's file-system calls have passed to the kernel
    /// ([`path_work`]).
    static PATH_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The path components this thread's metered file-system calls have passed so far. The
/// kernel walks each component of a path it is given, so this, not the count of calls,
/// grows with a path's depth; the protected check charges it against its bound (Task 12b
/// review round 2).
pub(crate) fn path_work() -> usize {
    PATH_WORK.with(std::cell::Cell::get)
}

/// Meters one file-system call on `p`: the components the kernel walks for it.
pub(crate) fn count_fs_call(p: &Path) {
    #[cfg(test)]
    FS_CALLS.with(|c| c.set(c.get() + 1));
    let walked = p.components().count().max(1);
    PATH_WORK.with(|w| w.set(w.get().saturating_add(walked)));
}

/// `std::fs::symlink_metadata`, metered.
pub(crate) fn lstat(p: &Path) -> std::io::Result<std::fs::Metadata> {
    count_fs_call(p);
    std::fs::symlink_metadata(p)
}

/// What resolving a path's links found.
struct Walk {
    /// The path with every link resolved, or `None` for a loop or an unreadable link.
    real: Option<PathBuf>,
    /// Some link on the way had a target with a `..` segment.
    parent_target: bool,
}

/// A path resolved once, as [`forms`], [`has_unresolved_link`] and [`in_git_dir`] would
/// read it, so a check of each entry below it costs at most a couple of file-system
/// calls rather than a walk of the whole path (Task 12b review round 2). Its calls are
/// metered ([`path_work`]).
pub(crate) struct Place {
    /// The path as given, joined but not normalized.
    written: PathBuf,
    lexical: PathBuf,
    /// With its links resolved; `None` for a loop or an unreadable link.
    real: Option<PathBuf>,
    /// Some link on the way had a target with a `..` segment.
    parent_target: bool,
    /// For each of [`Self::forms`], whether a directory above it looks like a git
    /// directory.
    above: Vec<bool>,
    /// For each form, whether it looks like a git directory itself: read when an entry
    /// below it is first resolved.
    is_git: std::cell::OnceCell<Vec<bool>>,
    /// For each form, what its path says of its entries' names, read when an entry below
    /// it is first judged ([`Self::names_below`]).
    names: std::cell::OnceCell<Vec<Option<NamesBelow>>>,
    /// What [`names_protected`] says of this place, when its directory's
    /// [`NamesBelow`] told.
    pub(crate) names_hit: Option<bool>,
}

impl Place {
    /// `p` resolved.
    pub(crate) fn new(p: &Path) -> Self {
        let walk = walk_links(p);
        let mut place = Self {
            written: p.to_path_buf(),
            lexical: normalize(p),
            real: walk.real,
            parent_target: walk.parent_target,
            above: Vec::new(),
            is_git: std::cell::OnceCell::new(),
            names: std::cell::OnceCell::new(),
            names_hit: None,
        };
        if !place.unresolved() {
            place.above = place
                .forms()
                .iter()
                .map(|f| f.ancestors().skip(1).any(looks_like_git_dir))
                .collect();
        }
        place
    }

    pub(crate) fn written(&self) -> &Path {
        &self.written
    }

    /// As [`has_unresolved_link`].
    pub(crate) fn unresolved(&self) -> bool {
        self.real.is_none() || self.parent_target
    }

    /// As [`forms`].
    pub(crate) fn forms(&self) -> Vec<PathBuf> {
        let mut out = vec![self.lexical.clone()];
        if let Some(real) = &self.real
            && *real != self.lexical
        {
            out.push(real.clone());
        }
        out
    }

    /// [`NamesBelow`] of each of its forms, made by `make` the first time.
    pub(crate) fn names_below(
        &self,
        make: impl Fn(&Path) -> Option<NamesBelow>,
    ) -> &[Option<NamesBelow>] {
        self.names
            .get_or_init(|| self.forms().iter().map(|f| make(f)).collect())
    }

    /// As [`in_git_dir`] of the form `f`, which is `self.forms()[i]`.
    pub(crate) fn in_git_dir(&self, i: usize, f: &Path) -> bool {
        self.above.get(i).copied().unwrap_or(true) || git_dir_name(f)
    }

    /// The entry `name` (one plain component) below `self`; `link` says whether it is a
    /// symlink, when its directory listing told. `None` when it is a link: where it leads
    /// is not known from `self`, and [`Self::new`] resolves it.
    pub(crate) fn child(&self, name: &std::ffi::OsStr, link: Option<bool>) -> Option<Self> {
        let place = |above| Self {
            written: self.written.join(name),
            lexical: self.lexical.join(name),
            real: self.real.as_ref().map(|r| r.join(name)),
            parent_target: self.parent_target,
            above,
            is_git: std::cell::OnceCell::new(),
            names: std::cell::OnceCell::new(),
            names_hit: None,
        };
        // Below a link that cannot be resolved nothing is read: the entry is unresolved
        // too.
        if self.unresolved() {
            return Some(place(Vec::new()));
        }
        let link = link.unwrap_or_else(|| {
            self.real
                .as_ref()
                .is_some_and(|r| lstat(&r.join(name)).is_ok_and(|m| m.file_type().is_symlink()))
        });
        if link {
            return None;
        }
        let is_git = self
            .is_git
            .get_or_init(|| self.forms().iter().map(|f| looks_like_git_dir(f)).collect());
        let above = self
            .above
            .iter()
            .zip(is_git)
            .map(|(&above, &is_git)| above || is_git)
            .collect();
        Some(place(above))
    }
}

/// `p` resolved one component at a time as the kernel would: each symlink is read and its
/// target walked in turn, and `..` drops the last real component, so a target with `..`
/// is followed correctly. Components that do not exist are kept as written.
fn walk_links(p: &Path) -> Walk {
    let mut pending: Vec<std::ffi::OsString> = p
        .components()
        .rev()
        .filter(|c| !matches!(c, Component::RootDir | Component::Prefix(_)))
        .map(|c| c.as_os_str().to_owned())
        .collect();
    let mut real = PathBuf::from("/");
    let mut hops = 0;
    let mut parent_target = false;
    while let Some(c) = pending.pop() {
        if c == "." {
            continue;
        }
        if c == ".." {
            real.pop();
            continue;
        }
        let next = real.join(&c);
        if lstat(&next).is_ok_and(|m| m.file_type().is_symlink()) {
            hops += 1;
            count_fs_call(&next);
            let target = match std::fs::read_link(&next) {
                Ok(target) if hops <= 40 => target,
                _ => {
                    return Walk {
                        real: None,
                        parent_target,
                    };
                }
            };
            parent_target |= target.components().any(|c| c == Component::ParentDir);
            if target.is_absolute() {
                real = PathBuf::from("/");
            }
            pending.extend(
                target
                    .components()
                    .rev()
                    .filter(|c| !matches!(c, Component::RootDir | Component::Prefix(_)))
                    .map(|c| c.as_os_str().to_owned()),
            );
        } else {
            real = next;
        }
    }
    Walk {
        real: Some(real),
        parent_target,
    }
}

/// Bash brace expansion of `word`: `a{b,c}d` and `{1..3}`, `{a..e}` sequences. `None`
/// when it would give more than `limit` words.
pub fn expand_braces(word: &str, limit: usize) -> Option<Vec<String>> {
    let b = word.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'{' || (i > 0 && b[i - 1] == b'$') {
            continue;
        }
        let mut depth = 0;
        let mut commas = Vec::new();
        let mut close = None;
        for (j, &c) in b.iter().enumerate().skip(i) {
            match c {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(j);
                        break;
                    }
                }
                b',' if depth == 1 => commas.push(j),
                _ => {}
            }
        }
        let Some(close) = close else { continue };
        let alternatives = if commas.is_empty() {
            match sequence(&word[i + 1..close], limit) {
                Some(Ok(seq)) => seq,
                Some(Err(())) => return None,
                None => continue,
            }
        } else {
            let mut bounds = vec![i];
            bounds.extend(&commas);
            bounds.push(close);
            bounds
                .windows(2)
                .map(|w| word[w[0] + 1..w[1]].to_owned())
                .collect()
        };
        let (pre, post) = (&word[..i], &word[close + 1..]);
        let mut out = Vec::new();
        for alt in alternatives {
            for expanded in expand_braces(&format!("{pre}{alt}{post}"), limit)? {
                out.push(expanded);
                if out.len() > limit {
                    return None;
                }
            }
        }
        return Some(out);
    }
    Some(vec![word.to_owned()])
}

/// `x..y` or `x..y..step` over integers or single letters. `None` if `inner` is not a
/// sequence, `Some(Err)` if it is longer than `limit`.
fn sequence(inner: &str, limit: usize) -> Option<Result<Vec<String>, ()>> {
    let parts: Vec<&str> = inner.split("..").collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let step: u64 = match parts.get(2) {
        Some(s) => s.parse::<i64>().ok()?.unsigned_abs().max(1),
        None => 1,
    };
    let as_char = |s: &str| {
        let mut c = s.chars();
        match (c.next(), c.next()) {
            (Some(ch), None) if ch.is_ascii_alphabetic() => Some(ch as i64),
            _ => None,
        }
    };
    let (from, to, letters) = match (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
        (Ok(a), Ok(b)) => (a, b, false),
        _ => (as_char(parts[0])?, as_char(parts[1])?, true),
    };
    let count = from.abs_diff(to) / step + 1;
    if count > limit as u64 {
        return Some(Err(()));
    }
    let dir: i128 = if to >= from {
        step as i128
    } else {
        -(step as i128)
    };
    let seq = (0..count as i128)
        .map(|k| from as i128 + k * dir)
        .map(|v| {
            if letters {
                char::from(v as u8).to_string()
            } else {
                v.to_string()
            }
        })
        .collect();
    Some(Ok(seq))
}

/// How deep and how wide [`scan_for_secrets`] looks before it gives up.
const SCAN_DEPTH: usize = 8;
const SCAN_ENTRIES: usize = 20_000;

/// Whether a file name looks like a secret wherever it is: `.env` and `.env.*` (but not
/// the example, sample and template names), SSH private keys, key and certificate stores
/// (`*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.keystore`) and credential files.
pub fn secret_file_name(name: &str) -> bool {
    is_env_name(name) || fold_forms(name).iter().any(|n| secret_name_in(n))
}

/// The secret file names other than `.env`, for a name already folded.
fn secret_name_in(name: &str) -> bool {
    ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"]
        .iter()
        .any(|k| name.starts_with(k))
        || [".pem", ".key", ".p12", ".pfx", ".keystore"]
            .iter()
            .any(|ext| name.ends_with(ext))
        || matches!(
            name,
            "credentials"
                | "credentials.json"
                | "credentials.toml"
                | ".git-credentials"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
        )
}

/// Whether a recursive read of `dir` may reach a secret: some entry has a secret name or
/// `is_secret` says so, a link leads out of the tree, or the tree is deeper than 8 levels
/// or holds more than 20,000 entries. Without `hidden`, the reader skips dot-files and
/// dot-directories (`rg`, `ag`), so the scan does too; it ignores links unless `follow`
/// says the reader follows them; and an ignore file with a `!` line (which can re-include
/// a hidden file) counts as a hit. A link's target is checked like an entry, since the
/// reader may reach a hidden one through it, and with `follow` a link to a directory
/// inside the tree is walked under the link's name, within the same bounds. `false` when
/// `dir` is not an existing directory.
pub(crate) fn scan_for_secrets(
    dir: &Path,
    hidden: bool,
    follow: bool,
    is_secret: &dyn Fn(&Path) -> bool,
) -> bool {
    let Ok(root) = std::fs::canonicalize(dir) else {
        return false;
    };
    if !root.is_dir() {
        return false;
    }
    // Each directory as the reader names it, and where it is.
    let mut stack = vec![(root.clone(), root.clone(), 0)];
    let mut seen = 0;
    while let Some((as_named, d, depth)) = stack.pop() {
        if !hidden && negates_ignore(&d) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > SCAN_ENTRIES {
                return true;
            }
            let path = as_named.join(entry.file_name());
            let real = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !hidden && name.starts_with('.') {
                continue;
            }
            if secret_file_name(&name) || is_secret(&path) || (real != path && is_secret(&real)) {
                return true;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                if !hidden && !follow {
                    continue;
                }
                match std::fs::canonicalize(&real) {
                    Ok(target) if !target.starts_with(&root) => return true,
                    Ok(target) => {
                        // The target may be a hidden entry the walk skips.
                        if target
                            .file_name()
                            .is_some_and(|n| secret_file_name(&n.to_string_lossy()))
                            || is_secret(&target)
                        {
                            return true;
                        }
                        if follow && target.is_dir() {
                            if depth + 1 > SCAN_DEPTH {
                                return true;
                            }
                            stack.push((path, target, depth + 1));
                        }
                    }
                    // A dangling link reads nothing.
                    Err(_) => {}
                }
            } else if kind.is_dir() {
                if depth + 1 > SCAN_DEPTH {
                    return true;
                }
                stack.push((path, real, depth + 1));
            }
        }
    }
    false
}

/// What [`scan_for_listed`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListedScan {
    /// Nothing below the directory is listed.
    Clear,
    /// Something below it is listed, or a link below it leads to a listed path.
    Found,
    /// The scan could not finish: the tree is deeper or wider than the bounds, a
    /// directory or entry could not be read, or a link leads to a directory outside it.
    Unfinished,
}

/// Whether a recursive read of `dir` may reach a path `.fusorignore` lists, where
/// `is_listed` answers for one absolute path (Ruling S13). Every entry is checked as
/// written below `dir` and with `dir`'s links resolved, hidden ones included whatever the
/// reader skips, and a link's target is checked too, whether or not the reader follows
/// links. A link to a directory inside the tree is walked under its own name as well; one
/// to a directory outside the tree is not walked: it makes the scan
/// [`ListedScan::Unfinished`], as do the bounds of [`scan_for_secrets`] and a directory
/// that cannot be listed. `Clear` when `dir` does not exist or is not a directory; the
/// caller checks `dir` itself.
pub(crate) fn scan_for_listed(dir: &Path, is_listed: &dyn Fn(&Path) -> bool) -> ListedScan {
    let root = match std::fs::canonicalize(dir) {
        Ok(root) => root,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return ListedScan::Clear;
        }
        Err(_) => return ListedScan::Unfinished,
    };
    if !root.is_dir() {
        return ListedScan::Clear;
    }
    let written = normalize(dir);
    let mut stack = vec![(written, root.clone(), 0)];
    let mut seen = 0;
    while let Some((as_written, real, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&real) else {
            return ListedScan::Unfinished;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return ListedScan::Unfinished;
            };
            seen += 1;
            if seen > SCAN_ENTRIES {
                return ListedScan::Unfinished;
            }
            let name = entry.file_name();
            let (w, r) = (as_written.join(&name), real.join(&name));
            if is_listed(&w) || is_listed(&r) {
                return ListedScan::Found;
            }
            let Ok(kind) = entry.file_type() else {
                return ListedScan::Unfinished;
            };
            if kind.is_symlink() {
                match std::fs::canonicalize(&r) {
                    Ok(target) if is_listed(&target) => return ListedScan::Found,
                    Ok(target) if target.is_dir() && !target.starts_with(&root) => {
                        return ListedScan::Unfinished;
                    }
                    // A directory inside the tree is walked again under the link's name,
                    // which a rule may name where the target's own path does not; a link
                    // back to an ancestor runs on into the bounds.
                    Ok(target) if target.is_dir() => {
                        if depth + 1 > SCAN_DEPTH {
                            return ListedScan::Unfinished;
                        }
                        stack.push((w, target, depth + 1));
                    }
                    // A link to a file not listed.
                    Ok(_) => {}
                    // A dangling link reads nothing.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return ListedScan::Unfinished,
                }
            } else if kind.is_dir() {
                if depth + 1 > SCAN_DEPTH {
                    return ListedScan::Unfinished;
                }
                stack.push((w, r, depth + 1));
            }
        }
    }
    ListedScan::Clear
}

/// Names a `!` line in an ignore file is tested against: if its pattern matches one, the
/// line may re-include a secret that `rg` and `ag` would otherwise skip.
const SECRET_SAMPLES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "server.pem",
    "server.key",
    "cert.p12",
    "cert.pfx",
    "app.keystore",
    "credentials",
    "credentials.json",
    "credentials.toml",
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".config",
    "gcloud",
];

/// Whether an ignore-file line re-includes (`!`) something whose last path segment could
/// match a secret name. `!.gitkeep` and `!.env.example` do not; `!.env`, `!*` and
/// `!.env*` do. A pattern that does not parse counts.
fn negation_may_reveal_secret(line: &str) -> bool {
    let Some(pattern) = line.trim().strip_prefix('!') else {
        return false;
    };
    let pattern = pattern.trim_matches('/');
    let last = pattern.rsplit('/').next().unwrap_or(pattern);
    if last.is_empty() || last == "**" {
        return true;
    }
    let Ok(glob) = GlobBuilder::new(last).case_insensitive(true).build() else {
        return true;
    };
    let m = glob.compile_matcher();
    SECRET_SAMPLES.iter().any(|s| m.is_match(s))
}

/// Whether the ignore file at `path` has a `!` line that may re-include a secret.
pub(crate) fn file_negates_secret(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.lines().any(negation_may_reveal_secret))
}

/// Whether `dir` holds an ignore file (`.ignore`, `.rgignore`, `.gitignore`) with a `!`
/// line that may re-include a secret, which `rg` and `ag` would then read.
pub(crate) fn negates_ignore(dir: &Path) -> bool {
    [".ignore", ".rgignore", ".gitignore"]
        .iter()
        .any(|f| file_negates_secret(&dir.join(f)))
}

/// The value of `core.KEY` in the given git config files, read literally (the last one
/// set wins in git; every value is returned here).
fn core_values(files: &[PathBuf], key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        let mut in_core = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_core = line.to_lowercase().starts_with("[core");
                continue;
            }
            if let Some((k, v)) = line.split_once('=')
                && in_core
                && k.trim().eq_ignore_ascii_case(key)
            {
                out.push(v.trim().trim_matches('"').to_owned());
            }
        }
    }
    out
}

/// The user's global git excludes files: `core.excludesFile` from `~/.gitconfig` and
/// `~/.config/git/config`, and the default `~/.config/git/ignore`.
pub(crate) fn global_excludes(home: &Path) -> Vec<PathBuf> {
    let files = [home.join(".gitconfig"), home.join(".config/git/config")];
    let mut out: Vec<PathBuf> = core_values(&files, "excludesfile")
        .into_iter()
        .map(|v| match v.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(v),
        })
        .collect();
    out.push(home.join(".config/git/ignore"));
    out
}

/// The hook directories `core.hooksPath` names in the project's `.git/config` and the
/// user's git config files (`~/.gitconfig`, `~/.config/git/config`), read literally. A
/// relative path is from the project root.
pub(crate) fn hooks_paths(project_root: &Path, home: &Path) -> Vec<PathBuf> {
    let files = [
        project_root.join(".git/config"),
        home.join(".gitconfig"),
        home.join(".config/git/config"),
    ];
    core_values(&files, "hookspath")
        .into_iter()
        .map(|v| {
            normalize(&match v.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => project_root.join(v),
            })
        })
        .collect()
}

/// Whether `dir` looks like a git directory as git itself accepts one: a `HEAD` entry of
/// any kind (a file or a symlink, dangling included) beside any of `objects`, `refs`,
/// `commondir` or `gitdir` (any kind, links included).
pub(crate) fn looks_like_git_dir(dir: &Path) -> bool {
    let exists = |name: &str| lstat(&dir.join(name)).is_ok();
    exists("HEAD")
        && ["objects", "refs", "commondir", "gitdir"]
            .iter()
            .any(|n| exists(n))
}

/// File names that make a directory a git directory or point git elsewhere.
/// Compared after Unicode lowercasing, as the default macOS file system folds case
/// (`pac\u{212A}ed-refs`, with a Kelvin sign, is `packed-refs`).
const GIT_DIR_FILES: &[&str] = &[
    "head",
    "commondir",
    "gitdir",
    "config.worktree",
    "packed-refs",
];

/// Whether writing `path` can create or configure a git directory: a file named `HEAD`,
/// `commondir`, `gitdir`, `config.worktree` or `packed-refs` anywhere, a `config` beside
/// a `HEAD`, `objects` or `refs` entry, or anything under a directory that looks like a git directory. git
/// discovers such a directory and runs what its config names (`core.fsmonitor`, hooks).
/// The protected check reads it through [`Place::in_git_dir`]; this whole-path form is
/// what that is tested against.
#[cfg(test)]
pub(crate) fn in_git_dir(path: &Path) -> bool {
    git_dir_name(path) || path.ancestors().skip(1).any(looks_like_git_dir)
}

/// The part of [`in_git_dir`] the path's name and its directory's entries decide.
fn git_dir_name(path: &Path) -> bool {
    // A `HEAD` entry, or `objects`/`refs`, beside it: the rest can be written next.
    let has_head = |d: &Path| {
        ["HEAD", "objects", "refs"]
            .iter()
            .any(|n| lstat(&d.join(n)).is_ok())
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    if name.as_deref().is_some_and(|n| {
        fold_forms(n)
            .iter()
            .any(|f| GIT_DIR_FILES.contains(&f.as_str()))
    }) {
        return true;
    }
    name.is_some_and(|n| fold_forms(&n).iter().any(|f| f == "config"))
        && path.parent().is_some_and(has_head)
}

/// Whether git, run in `dir`, would treat it as a repository it was not meant to find: a
/// directory other than `.git` that looks like a git directory, or one holding a `.git`
/// entry of any kind (a directory, a gitdir file or a symlink). The project root's own
/// `.git` is exempt (`is_root`).
pub(crate) fn embedded_git_dir(dir: &Path, is_root: bool) -> bool {
    let bare = dir.file_name().is_none_or(|n| n != ".git") && looks_like_git_dir(dir);
    bare || (!is_root && std::fs::symlink_metadata(dir.join(".git")).is_ok())
}

/// The remote names configured in the project's `.git/config` (`[remote "NAME"]`),
/// read literally.
pub(crate) fn configured_remotes(project_root: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(project_root.join(".git/config")) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let inner = l.strip_prefix('[')?.strip_suffix(']')?.trim();
            let (section, name) = inner.split_once(char::is_whitespace)?;
            section
                .eq_ignore_ascii_case("remote")
                .then(|| name.trim().trim_matches('"').to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // Task 12b review round 2: an entry resolved from its directory's [`Place`] reads as
    // the whole-path functions read it, through links, loops, `..` targets and git
    // directories alike.
    #[test]
    fn a_place_entry_reads_as_its_whole_path() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        std::fs::create_dir_all(t.join("a/b")).unwrap();
        std::fs::create_dir_all(t.join("g/objects")).unwrap();
        std::fs::write(t.join("g/HEAD"), "").unwrap();
        std::fs::create_dir_all(t.join("g/sub")).unwrap();
        std::fs::create_dir_all(t.join("h")).unwrap();
        std::fs::write(t.join("h/HEAD"), "").unwrap();
        symlink(t.join("a"), t.join("to_a")).unwrap();
        symlink("../a", t.join("a/b/up")).unwrap();
        symlink("loop", t.join("loop")).unwrap();
        symlink(t.join("g"), t.join("to_g")).unwrap();
        for d in [
            t,
            &t.join("a"),
            &t.join("a/b"),
            &t.join("g"),
            &t.join("g/sub"),
            &t.join("h"),
        ] {
            for n in ["config", "HEAD"] {
                let _ = std::fs::write(d.join(n), "");
            }
        }
        let dirs = [
            "", "a", "a/b", "to_a", "to_a/b", "a/b/up", "loop", "g", "g/sub", "to_g", "to_g/sub",
            "h", "a/../g", "missing",
        ];
        let names = [
            "a", "b", "up", "to_a", "loop", "config", "HEAD", "sub", "objects", "missing", "g",
        ];
        for d in dirs {
            let dir = t.join(d);
            let place = super::Place::new(&dir);
            for n in names {
                let path = dir.join(n);
                let name = std::ffi::OsStr::new(n);
                let entry = place
                    .child(name, None)
                    .unwrap_or_else(|| super::Place::new(&path));
                let forms = super::forms(&path);
                assert_eq!(entry.forms(), forms, "{d}/{n}");
                assert_eq!(
                    entry.unresolved(),
                    super::has_unresolved_link(&path),
                    "{d}/{n}"
                );
                if !entry.unresolved() {
                    for (i, f) in forms.iter().enumerate() {
                        assert_eq!(
                            entry.in_git_dir(i, f),
                            super::in_git_dir(f),
                            "{d}/{n}: {f:?}"
                        );
                    }
                }
            }
        }
    }

    // Task 12b review round 2: a directory's `NamesBelow` judges each entry by its name as
    // `names_protected` judges the entry's whole path.
    #[test]
    fn names_below_a_directory_read_as_the_whole_path() {
        let paths = |ps: &[&str]| ps.iter().map(std::path::PathBuf::from).collect::<Vec<_>>();
        let dirs = [
            "/",
            "/r",
            "/R",
            "/r/a",
            "/r/A",
            "/r/.config",
            "/r/a/.Config",
            "/r/.git",
            "/r/a/.vscode/x",
            "/h",
            "/h/.fusor",
            "/h/.fusor/x",
            "/h/hooks",
            "/h/hooks/x",
            "/other",
            "/other/.config",
            "/r/lefthook.yml",
            "/r/a/git",
        ];
        let names = [
            "a",
            "A",
            "git",
            "GIT",
            ".git",
            ".vscode",
            ".fusor",
            "hooks",
            "r",
            "R",
            "h",
            ".config",
            ".fusorignore",
            "lefthook-x",
            ".Lefthook.yml",
            "x",
            "HOOKS",
            ".envrc",
            "other",
        ];
        let root_sets = [
            paths(&["/r"]),
            paths(&["/r", "/R"]),
            paths(&["/r/a"]),
            paths(&["/"]),
            paths(&["/r/.vscode", "/other"]),
            paths(&["/r/.vscode"]),
        ];
        let fusor_sets = [
            paths(&["/h/.fusor"]),
            paths(&["/r/.fusor", "/h/.FUSOR"]),
            paths(&["/r/a"]),
        ];
        let hook_sets = [
            paths(&[]),
            paths(&["/h/hooks"]),
            paths(&["/r/a", "/other/x"]),
            paths(&["/r/a/git"]),
        ];
        let mut hits = 0;
        for d in dirs {
            for roots in &root_sets {
                for fusor in &fusor_sets {
                    for hooks in &hook_sets {
                        let below = super::NamesBelow::new(Path::new(d), roots, fusor, hooks)
                            .expect("an ASCII directory");
                        for n in names {
                            let whole =
                                super::names_protected(&Path::new(d).join(n), roots, fusor, hooks);
                            hits += usize::from(whole);
                            assert_eq!(
                                below.protects(std::ffi::OsStr::new(n)),
                                Some(whole),
                                "{d} / {n}, roots {roots:?}, fusor {fusor:?}, hooks {hooks:?}"
                            );
                        }
                    }
                }
            }
        }
        // Both answers are well represented.
        let all = dirs.len() * names.len() * root_sets.len() * fusor_sets.len() * hook_sets.len();
        assert!(hits > all / 10 && hits < all * 9 / 10, "{hits} of {all}");
        // A path that is not ASCII is checked in full.
        let roots = paths(&["/r"]);
        assert!(super::NamesBelow::new(Path::new("/r/caf\u{e9}"), &roots, &roots, &[]).is_none());
        let below = super::NamesBelow::new(Path::new("/r"), &roots, &paths(&["/h"]), &[]).unwrap();
        assert_eq!(below.protects(std::ffi::OsStr::new("\u{212a}")), None);
    }

    #[test]
    fn every_home_secret_path_is_a_secret_path() {
        let home = Path::new("/home/u");
        let all = super::home_secret_paths(home);
        assert_eq!(
            all.len(),
            super::SECRET_DIRS.len() + super::SECRET_FILES.len()
        );
        for p in all {
            assert!(
                super::is_secret_path(&p, home, Path::new("/home/u/.fusor")),
                "{p:?}"
            );
        }
    }

    use super::{ComponentGlob, fold, is_protected_path, secret_file_name};
    use std::path::Path;
    use unicode_normalization::UnicodeNormalization;

    /// Every full case fold that yields ASCII, as APFS compares names.
    #[test]
    fn fold_covers_every_full_fold_to_ascii() {
        for (from, to) in [
            ("\u{DF}", "ss"),
            ("\u{1E9E}", "ss"),
            ("\u{FB00}", "ff"),
            ("\u{FB01}", "fi"),
            ("\u{FB02}", "fl"),
            ("\u{FB03}", "ffi"),
            ("\u{FB04}", "ffl"),
            ("\u{FB05}", "st"),
            ("\u{FB06}", "st"),
            ("\u{17F}", "s"),
            ("\u{212A}", "k"),
            ("\u{37E}", ";"),
            ("\u{1FEF}", "`"),
            ("ABC", "abc"),
        ] {
            assert_eq!(fold(from), to, "{from:?}");
        }
        assert_eq!(fold(".\u{DF}h/id_rsa"), ".ssh/id_rsa");
        assert_eq!(fold("tru\u{FB06}.json"), "trust.json");
    }

    /// Where the three folds part: [`fold`] equates everything the case fold alone and the
    /// worker's NFD, case fold, NFC form equate (each string folds the same as its image
    /// under them), apart from strings holding U+0345, the combining iota subscript, alone
    /// or inside a precomposed Greek letter. Its full case fold is a starter (`ι`), so it
    /// moves across combining marks, and the three equate different names; that is why the
    /// checks that deny keep the narrow forms beside [`fold`] ([`FOLDS`], the worker's
    /// `folds`). Folding twice changes nothing. Checked for every scalar value alone and
    /// among combining marks.
    #[test]
    fn fold_covers_the_narrow_folds_apart_from_the_iota_subscript() {
        let canonical = |s: &str| -> String {
            let d: String = s.nfd().collect();
            caseless::default_case_fold_str(&d).nfc().collect()
        };
        let iota = |s: &str| s.nfd().any(|c| c == '\u{345}');
        let mut left_out = 0;
        // A scalar value no fold changes and that combines with nothing cannot tell them
        // apart, so only the others are tried (which keeps the test fast).
        let interesting = |c: char| {
            let s = c.to_string();
            unicode_normalization::char::canonical_combining_class(c) != 0
                || fold(&s) != s
                || canonical(&s) != s
                || caseless::default_case_fold_str(&s) != s
        };
        for c in (0..=0x10FFFFu32)
            .filter_map(char::from_u32)
            .filter(|&c| interesting(c))
        {
            for s in [c.to_string(), format!("{c}\u{301}"), format!("a{c}\u{308}")] {
                let f = fold(&s);
                assert_eq!(fold(&f), f, "{s:?}");
                if iota(&s) {
                    left_out += 1;
                    continue;
                }
                assert_eq!(fold(&caseless::default_case_fold_str(&s)), f, "{s:?}");
                assert_eq!(fold(&canonical(&s)), f, "{s:?}");
            }
        }
        // Only the Greek iota-subscript letters and U+0345 itself are left out.
        assert!(left_out < 300, "{left_out}");
    }

    /// `.env.example` and its kin are not secret in the narrow form only (the case fold,
    /// as before): a look-alike that only NFKC folds to one is another file, and secret.
    #[test]
    fn env_exceptions_use_the_narrow_fold() {
        assert!(!secret_file_name(".env.example"));
        assert!(!secret_file_name(".env.EXAMPLE"));
        assert!(!secret_file_name(".env.\u{17F}ample"));
        assert!(secret_file_name(".env.\u{FF45}xample"));
        assert!(secret_file_name(".\u{FF45}nv"));
        assert!(secret_file_name(".env.local"));
    }

    /// A name the case fold catches stays caught where NFKC would change it: a combining
    /// mark composes into the letter before it, and a fullwidth solidus becomes `/`.
    #[test]
    fn checks_match_in_either_fold() {
        let fusor = Path::new("/hm/u/.fusor");
        assert!(secret_file_name("id_rsa\u{300}"));
        assert!(secret_file_name("ID_RSA\u{301}.pub"));
        assert!(secret_file_name("id_rsa.\u{FF50}\u{FF55}\u{FF42}"));
        let root = Path::new("/w/r");
        assert!(is_protected_path(
            Path::new("/w/r/lefthook\u{301}.yml"),
            root,
            fusor
        ));
        assert!(is_protected_path(
            Path::new("/w/r/.LEFTHOOK\u{301}"),
            root,
            fusor
        ));
        assert!(is_protected_path(
            Path::new("/w/r/.husky\u{FF0F}x/pre-commit"),
            root,
            fusor
        ));
    }

    /// Review m1: the `lefthook` prefixes hold under either fold, with any combining mark
    /// after the prefix's last letter (NFKC alone composes `k` and an acute into `ḱ`).
    #[test]
    fn lefthook_prefixes_hold_under_either_fold() {
        let (root, fusor) = (Path::new("/w/r"), Path::new("/hm/u/.fusor"));
        let marks = (0x300..0x2FFFFu32)
            .filter_map(char::from_u32)
            .filter(|&c| unicode_normalization::char::canonical_combining_class(c) != 0);
        for m in marks {
            for name in ["lefthook", ".lefthook", "LEFTHOOK", ".LeftHook"] {
                let p = root.join(format!("{name}{m}.yml"));
                assert!(is_protected_path(&p, root, fusor), "{p:?}");
            }
        }
    }

    /// The ASCII fast paths give what the full folds give: for every ASCII string the
    /// case fold, NFKC and the NFD/fold/NFC form are its ASCII lowercase, and the secret
    /// and env name checks agree with their reading under every fold (PR #50, CI timing).
    #[test]
    fn ascii_fast_paths_match_the_full_folds() {
        use super::{FOLDS, case_fold, fold_forms, fold_unicode, is_env_name, secret_name_in};
        let canonical = |s: &str| -> String {
            let d: String = s.nfd().collect();
            caseless::default_case_fold_str(&d).nfc().collect()
        };
        let ascii: Vec<String> = (0u8..128)
            .flat_map(|a| (0u8..128).map(move |b| format!("{}{}", a as char, b as char)))
            .collect();
        for s in &ascii {
            assert_eq!(fold(s), fold_unicode(s), "{s:?}");
            assert_eq!(case_fold(s), caseless::default_case_fold_str(s), "{s:?}");
            assert_eq!(canonical(s), s.to_ascii_lowercase(), "{s:?}");
        }
        // The name checks against a slow reading: every fold, no shortcut.
        let slow_env = |name: &str| {
            let env = FOLDS.iter().any(|f| {
                let n = f(name);
                n == ".env" || n.starts_with(".env.")
            });
            env && !super::ENV_EXCEPTIONS.contains(&caseless::default_case_fold_str(name).as_str())
        };
        let slow_secret =
            |name: &str| slow_env(name) || FOLDS.iter().any(|f| secret_name_in(&f(name)));
        let bases = [
            ".env",
            ".env.local",
            ".env.example",
            ".env.sample",
            ".env.template",
            "env",
            ".envrc",
            "id_rsa",
            "id_rsa.pub",
            "id_ed25519",
            "x.pem",
            "x.key",
            "a.p12",
            "b.pfx",
            "k.keystore",
            "credentials",
            "credentials.json",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            "README.md",
            "main.rs",
            "f0.rs",
            ".gitignore",
            "config",
            "HEAD",
        ];
        let mut names: Vec<String> = Vec::new();
        for b in bases {
            names.extend([
                b.to_owned(),
                b.to_ascii_uppercase(),
                format!("x{b}"),
                format!("{b}x"),
                b.replace('s', "\u{17F}"),
                b.replace('e', "\u{FF45}"),
                format!("{b}\u{301}"),
                b.replace('k', "\u{212A}"),
            ]);
        }
        names.extend(ascii.iter().cloned());
        for n in &names {
            assert_eq!(is_env_name(n), slow_env(n), "{n:?}");
            assert_eq!(secret_file_name(n), slow_secret(n), "{n:?}");
            let forms = fold_forms(n);
            for f in FOLDS {
                assert!(forms.contains(&f(n)), "{n:?}");
            }
        }
    }

    /// The name and path checks a search makes per file stay cheap (PR #50, CI timing):
    /// ASCII names and paths take the fast paths. Timed against the same checks on
    /// inputs one non-ASCII letter apart, which take the full folds, in the same run and
    /// interleaved, so a loaded machine slows both alike (PR #53 review of 909db89).
    #[test]
    fn per_file_secret_checks_are_cheap() {
        let (home, fusor) = (Path::new("/hm/u"), Path::new("/hm/u/.fusor"));
        let mut hits = 0;
        let mut run = |tag: &str, from: usize| {
            let start = std::time::Instant::now();
            for i in from..from + 2_000 {
                let name = format!("f{i}{tag}.rs");
                hits += usize::from(secret_file_name(&name));
                let p = Path::new("/w/r/a/b/c/d/e")
                    .join(format!("d1{tag}"))
                    .join(&name);
                hits += usize::from(super::is_secret_path(&p, home, fusor));
            }
            start.elapsed()
        };
        let (mut fast, mut slow) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for round in 0..10 {
            fast += run("", round * 2_000);
            slow += run("é", round * 2_000);
        }
        assert_eq!(hits, 0);
        // About 0.1 s fast and 1 s slow in a debug build; without the fast paths the two
        // are the same.
        assert!(fast < std::time::Duration::from_secs(2), "{fast:?}");
        assert!(fast * 3 < slow, "fast {fast:?}, slow {slow:?}");
    }

    /// A component is read as Bash reads it unquoted, and broadly as any quoting could
    /// make it: a `[` that opens nothing is literal, and a class the policy does not read
    /// matches any one character.
    #[test]
    fn component_glob_reads_bash_bracket_expressions() {
        for literal in ["[", "a[b", "[]", "x = []", "a]b", "{a}"] {
            assert!(!ComponentGlob::new(literal).is_pattern(), "{literal}");
            assert!(
                ComponentGlob::new(literal).matches(literal, false),
                "{literal}"
            );
        }
        for pattern in ["*", "a?", "[ab]", "[!]", "[[:alpha:]]"] {
            assert!(ComponentGlob::new(pattern).is_pattern(), "{pattern}");
        }
        // (pattern, name, exact, broad)
        for (pattern, name, exact, broad) in [
            ("secret[.]yaml", "secret.yaml", true, true),
            ("[[:alpha:]]ecret.yaml", "secret.yaml", true, true),
            ("[![:alpha:]]x", "ax", true, true),
            ("secret.[[=y=]]aml", "secret.yaml", true, true),
            ("[]s]ecret", "secret", true, true),
            ("[]s]ecret", "]ecret", true, true),
            ("secret.[!Y]aml", "secret.yaml", true, true),
            ("secret.[!y]aml", "secret.yaml", true, true),
            ("[!1]", "1", false, true),
            ("[a-]x", "-x", true, true),
            ("[x-z]", "Y", true, true),
            ("secret*", "SECRET.yaml", true, true),
            ("secret*", "public.yaml", false, false),
            ("secret*", "secre", false, false),
            ("*.yaml", "x.yml", false, false),
            ("s*[.]yaml", "secret.YAML", true, true),
            ("[ab]", "c", false, false),
            ("[ab]", "B", true, true),
            ("[a]x[b]", "[a]xb", false, true),
            ("[a]x[b]", "[a]x[b]", false, true),
            ("[ab][ab]", "a", false, true),
            ("[ab][ab]", "]", false, true),
            ("[ab][ab]", "s", false, false),
            ("[ab][ab]", "ss", false, false),
            ("[a-c]x", "Bx", true, true),
            ("[x a-c]y", "by", true, true),
            ("[!a]", "a", true, true),
            ("[x[:alpha:]]", "q", true, true),
            ("{a}*", "{a}x", true, true),
            ("{a}*", "ax", false, false),
            ("\\*", "\\x", true, true),
            ("*.RS", "main.rs", true, true),
            ("[a]*", "[a]x", false, true),
            ("[a]*", "ax", true, true),
            ("a[b", "a[b", true, true),
            ("a[b", "ab", false, false),
            ("?", "", false, false),
            ("*", "", true, true),
            // A later negated expression matches where the earliest `[` holds nothing.
            ("*[a]*[!b]", "ac", true, true),
            ("*[a][^b]", "ac", true, true),
            ("*[o]*[!x]", "tok.dat", true, true),
        ] {
            let mut g = ComponentGlob::new(pattern);
            assert_eq!(g.matches(name, false), exact, "{pattern} ~ {name} exact");
            assert_eq!(g.matches(name, true), broad, "{pattern} ~ {name} broad");
        }
    }

    /// The broad reading holds the exact one: over generated patterns and names, every
    /// name the exact reading matches, the broad reading matches too.
    #[test]
    fn component_glob_broad_reading_holds_the_exact_one() {
        const TOKENS: [&str; 16] = [
            "*",
            "?",
            "[",
            "]",
            "!",
            "^",
            "-",
            "a",
            "b",
            "c",
            "A",
            "x",
            "[:alpha:]",
            "[!",
            "[^",
            "[a-c]",
        ];
        const NAME: [char; 9] = ['a', 'b', 'c', 'A', 'x', '[', ']', '-', '!'];
        // xorshift64, seeded, so a failure is reproducible.
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound as u64) as usize
        };
        let mut wrong = Vec::new();
        for _ in 0..50_000 {
            let pattern: String = (0..1 + next(10))
                .map(|_| TOKENS[next(TOKENS.len())])
                .collect();
            let mut g = ComponentGlob::new(&pattern);
            for _ in 0..16 {
                let name: String = (0..next(5)).map(|_| NAME[next(NAME.len())]).collect();
                if g.matches(&name, false) && !g.matches(&name, true) {
                    wrong.push(format!("{pattern:?} ~ {name:?}"));
                }
            }
        }
        wrong.sort();
        wrong.dedup();
        assert!(
            wrong.is_empty(),
            "{} pairs: {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(20)]
        );
    }

    /// A match is charged the steps it takes, not the worst case: a long bracketed
    /// pattern is turned away on its literal prefix or suffix in a few steps, the broad
    /// reading pays for each character it reads to find a member and for each state and
    /// `]` it reaches, and a match past its limit stops with `None`.
    #[test]
    fn component_glob_charges_the_work_it_does() {
        let mut g = ComponentGlob::new(&"a[0] = b[1] + c[i]; ".repeat(50));
        for name in ["entry1.txt", "a[0] = b[1] + c[i]; x"] {
            let mut work = 0;
            assert_eq!(
                g.matches_within(name, true, &mut work, usize::MAX),
                Some(false)
            );
            assert!(work <= 4, "{name}: {work}");
        }
        // A name too short for the literal text, or one that leaves it, costs no more
        // than reading that text.
        for (pattern, name, most) in [
            ("abc*xyz", "ab", 1),
            ("abcdefghij*[ab]", "abcdefghiX", 11),
            ("[ab]*klmnopqrst", "a0123456789", 2),
        ] {
            let mut work = 0;
            assert_eq!(
                ComponentGlob::new(pattern).matches_within(name, true, &mut work, usize::MAX),
                Some(false)
            );
            assert!(work <= most, "{pattern} ~ {name}: {work}");
        }
        let mut brackets = ComponentGlob::new(&"[ab]".repeat(50));
        // No member of any reading holds `s`: the whole pattern is read to learn it.
        let mut work = 0;
        assert_eq!(
            brackets.matches_within("s", true, &mut work, usize::MAX),
            Some(false)
        );
        assert!(work >= 200, "{work}");
        let mut work = 0;
        assert_eq!(
            brackets.matches_within("s", false, &mut work, usize::MAX),
            Some(false)
        );
        assert!(work <= 8, "{work}");
        // Every `]` is a state after each `a`, and each is paid for.
        let mut work = 0;
        assert_eq!(
            brackets.matches_within(&"a".repeat(20), true, &mut work, usize::MAX),
            Some(true)
        );
        assert!(work >= 20 * 50, "{work}");
        let mut star = ComponentGlob::new(&"?*".repeat(500));
        let mut work = 0;
        assert_eq!(
            star.matches_within(&"n".repeat(250), true, &mut work, 10_000),
            None
        );
        assert!(work > 10_000);
    }
}
