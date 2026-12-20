//! The delegation limits (Ruling 17): starting values in one struct, so a profile can
//! override them. A level overrides `max_attempts`, `lead_decisions`,
//! `step_budget_max_cents` and `step_budget_max_s` (`profile::LimitOverrides`), and sets
//! the routing rules (`profile::Level::apply`).

use fusor_git::Caps;

use crate::router::RoutingRules;

/// Every limit the supervisor enforces. [`Limits::default`] holds Ruling 17's values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Attempts per step: the first run plus one retry. Gate regressions and review
    /// rejections share them.
    pub max_attempts: u8,
    /// Lead decisions per step; after that the lead takes over or gives up.
    pub lead_decisions: u8,
    /// Reviewer denials in a row that park a task.
    pub denials_in_a_row: u32,
    /// Reviewer denials in total that park a task.
    pub denials_total: u32,
    /// Words of a report's `notes`; longer notes are cut and flagged `NotesTruncated`.
    pub notes_words: usize,
    /// Characters of a report's `notes`, applied together with `notes_words`.
    pub notes_chars: usize,
    /// A budget raise's share of the session ceiling's remainder, in percent. A step gets
    /// one raise (`StepCounters::raised`).
    pub raise_pct_of_ceiling: u8,
    /// A budget raise's share of the step's original budget when no ceiling is set, in percent.
    pub raise_pct_of_budget: u8,
    /// The most a brief's budget may ask for, in cents.
    pub step_budget_max_cents: u32,
    /// The longest wall clock a brief's budget may ask for, in seconds.
    pub step_budget_max_s: u32,
    /// The session ceiling (`--max-budget-usd`) in cents, over lead, sidekicks and takeover.
    /// `None` means no ceiling, as in M0.
    pub session_ceiling_cents: Option<u32>,
    /// Takeover cycles per step; Takeover gates failing back into Takeover counts as one.
    pub takeover_cycles: u8,
    /// Takeovers of one `TaskKind` in a session that stop delegation of that kind.
    pub circuit_breaker_takeovers: u32,
    /// The hard diff limit in changed lines.
    pub diff_max_lines: u64,
    /// The hard diff limit in bytes of patch.
    pub diff_max_bytes: u64,
    /// The share of Edit results that get the full packet, in percent.
    pub full_packet_sample_pct: u8,
    /// Characters of hunks inline in a review packet; the rest is read by `ReadDiff`.
    pub packet_inline_chars: usize,
    /// The most bytes of one gate log kept: past it, only the first `gate_log_bytes` bytes
    /// are kept and the log is marked cut (Task 11 review, Ruling S30).
    pub gate_log_bytes: u64,
    /// The largest manifest side parsed for embedded runner config; a bigger one counts as
    /// changed (Task 11 review).
    pub manifest_parse_bytes: u64,
    /// Fix rounds after final gates fail (Ruling 54).
    pub final_gate_fix_rounds: u8,
    /// Free bytes on the tasks root's filesystem needed to start a task (Ruling 63).
    pub min_free_bytes: u64,
    /// Capture caps, passed to every snapshot and capture (Ruling 49).
    pub capture: Caps,
    /// The largest base file a Query's citation is checked against; a citation of a bigger
    /// file is dropped unread (Task 14).
    pub citation_file_bytes: u64,
    /// The lead's configured output cap also bounds each live observation.
    pub scout_cap_chars: usize,
    /// The most findings of one Query report that are checked; the rest are dropped
    /// (Task 14).
    pub query_findings_max: usize,
    /// The level's routing rules: advice, never a limit `Delegate start` enforces (Ruling
    /// P13). None by default, so nothing is advised against.
    pub routing: RoutingRules,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_attempts: 2,
            lead_decisions: 3,
            denials_in_a_row: 3,
            denials_total: 20,
            notes_words: 200,
            notes_chars: 2_000,
            raise_pct_of_ceiling: 25,
            raise_pct_of_budget: 100,
            step_budget_max_cents: 1_000,
            step_budget_max_s: 7_200,
            session_ceiling_cents: None,
            takeover_cycles: 2,
            circuit_breaker_takeovers: 3,
            diff_max_lines: 3_000,
            diff_max_bytes: 1 << 20,
            full_packet_sample_pct: 10,
            packet_inline_chars: 20_000,
            gate_log_bytes: 4 << 20,
            manifest_parse_bytes: 1 << 20,
            final_gate_fix_rounds: 1,
            min_free_bytes: 5 << 30,
            capture: Caps::default(),
            citation_file_bytes: 4 << 20,
            scout_cap_chars: fusor_config::DEFAULT_CAP_CHARS,
            query_findings_max: 1_000,
            routing: RoutingRules::default(),
        }
    }
}
