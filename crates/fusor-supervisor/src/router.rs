//! Rules-only routing (plan 3, Task 11, Ruling P13): advice on whether a brief should be
//! delegated, from the level's [`RoutingRules`]. The router looks only at the brief's
//! `files` against the rules' path globs and at how many there are; it never reads a file
//! and never calls a model. Its advice never blocks a delegation: `Delegate start` returns
//! advice against one as a tool error, and the lead may start the task anyway with a
//! `reason`, which is journalled as `RouterOverride`.

use std::path::Path;

use fusor_protocol::task::TaskBrief;
use globset::{Glob, GlobBuilder};
use serde::Deserialize;

/// Which work a level keeps on the lead.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingRules {
    /// Repository-relative globs matched against each path and its ancestors, ignoring
    /// ASCII case. `*` stays within one component. `**/auth/**` includes `auth` itself.
    #[serde(default)]
    pub keep_on_lead: Vec<String>,
    /// The most files a delegated brief should name; `None` for no limit.
    #[serde(default)]
    pub max_files: Option<u32>,
}

impl RoutingRules {
    /// The globs in `keep_on_lead` that do not parse; the router skips them.
    pub fn invalid_globs(&self) -> Vec<&str> {
        self.keep_on_lead
            .iter()
            .filter(|g| glob(g).is_none())
            .map(String::as_str)
            .collect()
    }
}

/// The router's advice on one brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advice {
    Delegate,
    /// Keep the step on the lead, and why, in a sentence the lead reads.
    KeepOnLead {
        why: String,
    },
}

/// The rules-only router.
pub struct Router;

impl Router {
    /// Advice on delegating `brief` under `rules`: against it when a file matches a
    /// `keep_on_lead` glob (the first such file and glob are named) or when the brief names
    /// more files than `max_files`.
    pub fn advise(brief: &TaskBrief, rules: &RoutingRules) -> Advice {
        let globs: Vec<_> = rules
            .keep_on_lead
            .iter()
            .filter_map(|g| Some((g.as_str(), glob(g)?.compile_matcher())))
            .collect();
        for file in &brief.files {
            let rel = relative(file);
            for (text, g) in &globs {
                if rel
                    .ancestors()
                    .any(|p| !p.as_os_str().is_empty() && g.is_match(p))
                {
                    return Advice::KeepOnLead {
                        why: format!(
                            "the brief names {}, which this level's routing rules keep on the \
                             lead (`{text}`)",
                            file.display()
                        ),
                    };
                }
            }
        }
        if let Some(max) = rules.max_files
            && brief.files.len() > max as usize
        {
            return Advice::KeepOnLead {
                why: format!(
                    "the brief names {} files, over the {max} this level's routing rules \
                     delegate",
                    brief.files.len()
                ),
            };
        }
        Advice::Delegate
    }
}

/// Matching ancestors already covers descendants, so match `dir/**` on `dir` itself.
fn glob(pattern: &str) -> Option<Glob> {
    let pattern = pattern.strip_suffix("/**").unwrap_or(pattern);
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .case_insensitive(true)
        .build()
        .ok()
}

/// `path` without a leading `./` or `/`, so globs match it as relative to the root.
fn relative(path: &Path) -> &Path {
    let p = path.strip_prefix(".").unwrap_or(path);
    p.strip_prefix("/").unwrap_or(p)
}
