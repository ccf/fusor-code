//! Result rows (`results.jsonl`) and the run summary (`summary.json`).
//!
//! Money is summed from each task's own `cost_usd`, which comes from Fusor's result, and is
//! never recomputed from usage. An unknown cost stays unknown: one unknown row makes the
//! summary's totals unknown rather than smaller.

use std::io;
use std::path::Path;

use fusor_protocol::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

/// What the summary says about its own sample size.
pub const SUMMARY_NOTE: &str = "small sample: shows large problems, not small differences";

/// One task's outcome, one line of `results.jsonl`.
#[derive(Debug, Clone, Serialize)]
pub struct ResultRow {
    pub id: String,
    pub arm: String,
    pub resolved: bool,
    /// The agent's exit code; `None` when it did not run or was killed.
    pub exit_code: Option<i32>,
    /// The agent's reported spend; `None` when unknown, never 0 for unknown.
    #[serde(serialize_with = "decimal_number")]
    pub cost_usd: Option<Decimal>,
    /// Known charges when at least one critic attempt has unknown cost.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "decimal_number"
    )]
    pub known_cost_usd: Option<Decimal>,
    /// How long the agent ran.
    pub wall_clock_s: Option<f64>,
    pub num_turns: Option<u64>,
    /// Fusor's `fusor.model_usage`, as reported.
    pub usage_by_model: Value,
    pub model: String,
    /// The lead's effort when the run names it; `None` when the arm's level sets it.
    pub effort: Option<String>,
    /// The sidekick and level of an arm that delegates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidekick_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// Which repeat of a comparison this is, from 1; `None` outside one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat: Option<u32>,
    pub fusor_version: Option<String>,
    pub fusor_git_sha: Option<String>,
    pub permissions_sha256: String,
    /// Why the task failed to run, or how the agent's session ended when it did not
    /// complete. `None` when everything ran; an unresolved task can still have none.
    pub error_class: Option<String>,
    /// Lead-plus-sidekick metrics, which the lead-only arm does not have.
    pub takeover_rate: Option<f64>,
    pub delegation_share: Option<f64>,
    /// The error class a row had before grading replaced it with `not_graded`.
    pub prior_error_class: Option<String>,
    /// Whether the agent ran with `--approve-exec-config` (Ruling 68): its result's
    /// `fusor.approve_exec_config`, else the runner's option.
    pub approve_exec_config: bool,
    /// The result's `fusor.delegation`: `on`, `off: --no-delegate` or `off: <reason>`.
    pub delegation: Option<String>,
    /// The result's `fusor.outcome.needs_you`: the run left something for a person, such as
    /// failed final gates or a held landing, though its turn completed. `None` when the
    /// result does not say (a run without delegation).
    pub needs_you: Option<bool>,
}

impl ResultRow {
    /// A row for a task that has not run yet: unresolved, everything else unknown.
    pub fn new(id: &str, arm: &str) -> Self {
        Self {
            id: id.to_owned(),
            arm: arm.to_owned(),
            resolved: false,
            exit_code: None,
            cost_usd: None,
            known_cost_usd: None,
            wall_clock_s: None,
            num_turns: None,
            usage_by_model: Value::Null,
            model: String::new(),
            effort: None,
            sidekick_model: None,
            level: None,
            repeat: None,
            fusor_version: None,
            fusor_git_sha: None,
            permissions_sha256: String::new(),
            error_class: None,
            takeover_rate: None,
            delegation_share: None,
            prior_error_class: None,
            approve_exec_config: false,
            delegation: None,
            needs_you: None,
        }
    }
}

/// A decimal as a JSON number (Fusor's `-p` result reports cost as a number too).
fn decimal_number<S: Serializer>(d: &Option<Decimal>, s: S) -> Result<S::Ok, S::Error> {
    match d.and_then(|d| d.to_f64()) {
        Some(f) => s.serialize_f64(f),
        None => s.serialize_none(),
    }
}

fn decimal_json(d: Option<Decimal>) -> Value {
    d.and_then(|d| d.to_f64()).map_or(Value::Null, |f| json!(f))
}

/// The `summary.json` object for `rows`.
pub fn summarize(arm: &str, rows: &[ResultRow], as_of: Timestamp) -> Value {
    let n = rows.len();
    let resolved = rows.iter().filter(|r| r.resolved).count();
    let unknown = rows.iter().filter(|r| r.cost_usd.is_none()).count();
    // A sum too large for a decimal is unknown too, never a wrapped or clamped number.
    let total: Option<Decimal> = if unknown > 0 {
        None
    } else {
        rows.iter()
            .filter_map(|r| r.cost_usd)
            .try_fold(Decimal::ZERO, Decimal::checked_add)
    };
    let mean = total.filter(|_| n > 0).map(|t| t / Decimal::from(n));
    let mut walls: Vec<f64> = rows.iter().filter_map(|r| r.wall_clock_s).collect();
    walls.sort_by(f64::total_cmp);
    let median = match walls.len() {
        0 => None,
        k if k % 2 == 1 => Some(walls[k / 2]),
        k => Some((walls[k / 2 - 1] + walls[k / 2]) / 2.0),
    };
    let mut s = json!({
        "arm": arm,
        "n": n,
        "resolved": resolved,
        "resolve_rate": (n > 0).then(|| resolved as f64 / n as f64),
        "total_cost_usd": decimal_json(total),
        "mean_cost_usd": decimal_json(mean),
        "median_wall_clock_s": median,
        "as_of": as_of.rfc3339_seconds(),
        "note": SUMMARY_NOTE,
    });
    if unknown > 0 {
        s["unknown_cost_rows"] = json!(unknown);
        if rows.iter().any(|r| r.known_cost_usd.is_some())
            && let Some(known) = rows
                .iter()
                .filter_map(|r| r.cost_usd.or(r.known_cost_usd))
                .try_fold(Decimal::ZERO, Decimal::checked_add)
            && !known.is_zero()
        {
            s["known_cost_usd"] = decimal_json(Some(known));
        }
    } else if total.is_none() {
        // Every row's cost is known, so the sum overflowed.
        s["cost_overflow"] = json!(true);
    }
    s
}

/// Sets `resolved` from an official SWE-bench harness report for each row the report
/// lists: true for `resolved_ids`, false otherwise. A row in `error_ids` gets error class
/// `harness_error` unless it already has one. Rows the report does not mention are left
/// alone.
pub fn apply_swebench_report(rows: &mut [ResultRow], report: &Value) {
    let ids = |key: &str| -> Vec<&str> {
        report
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let resolved = ids("resolved_ids");
    let errors = ids("error_ids");
    let listed: Vec<&str> = [
        "resolved_ids",
        "unresolved_ids",
        "error_ids",
        "empty_patch_ids",
    ]
    .iter()
    .flat_map(|k| ids(k))
    .collect();
    for row in rows.iter_mut().filter(|r| listed.contains(&r.id.as_str())) {
        row.resolved = resolved.contains(&row.id.as_str());
        if errors.contains(&row.id.as_str()) && row.error_class.is_none() {
            row.error_class = Some("harness_error".into());
        }
    }
}

/// Rewrites `path` with one JSON line per row, replacing it atomically.
pub fn write_results(path: &Path, rows: &[ResultRow]) -> io::Result<()> {
    let mut text = String::new();
    for r in rows {
        text.push_str(&serde_json::to_string(r).map_err(io::Error::other)?);
        text.push('\n');
    }
    write_atomic(path, text.as_bytes())
}

/// Writes `bytes` to a sibling temporary file, then renames it over `path`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}
