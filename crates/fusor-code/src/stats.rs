//! `fusor stats`: a session's usage and cost per model, cold resumes and unexpected cache
//! misses, all read from its log, with its sidekick sessions' spend summed in (Ruling 35),
//! and, for a session that delegated, wasted spend, the delegation share and the routing
//! overrides from its journal.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::str::FromStr;

use fusor_protocol::critic::{Depth, Outcome};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{StepId, TaskId, TaskState};
use fusor_protocol::{
    Access, AgentRole, CacheTier, CompactionDisposition, CompactionReason, ErrorClass, LogEvent,
    ModelRef, ProviderId, SessionMeta, TierFamily, Timestamp, Usage,
};
use fusor_provider::cache;
use fusor_provider::pricing::{
    BUILTIN_PRICES, PriceTable, load_price_table, row_family, turn_cost,
};
use fusor_store::{JournalRecord, LogRecord, SessionId, SessionStore, StoreError};
use fusor_tui::{Charge, CostRole, ModelCost, SessionCost};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{Date, SignedDuration};

use crate::{Launch, exit};

/// Tokens and cost. `cost_usd` is `None` once anything in it has no price or the sum
/// overflows: an unknown cost is never shown as zero.
#[derive(Debug, Clone, PartialEq)]
pub struct Tally {
    pub usage: Usage,
    pub cost_usd: Option<Decimal>,
    /// Preserve priced attempts even when another attempt on this model is unknown.
    known: Option<Decimal>,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            usage: Usage::default(),
            cost_usd: Some(Decimal::ZERO),
            known: Some(Decimal::ZERO),
        }
    }
}

impl Tally {
    fn charge(&self) -> Charge {
        match self.cost_usd {
            Some(amount) => Charge::Known(amount),
            None => Charge::Unknown(self.partial_usd()),
        }
    }

    fn add(&mut self, usage: &Usage, cost: Option<Decimal>) {
        self.absorb(&Self {
            usage: *usage,
            cost_usd: cost,
            known: Some(cost.unwrap_or_default()),
        });
    }

    fn absorb(&mut self, other: &Self) {
        self.usage.add(&other.usage);
        // A sum past `Decimal::MAX`, which only a crafted log holds, is unknown too.
        self.cost_usd = self
            .cost_usd
            .zip(other.cost_usd)
            .and_then(|(a, b)| a.checked_add(b));
        self.known = self
            .known
            .zip(other.known)
            .and_then(|(a, b)| a.checked_add(b));
    }

    pub fn partial_note(&self) -> String {
        self.partial_usd()
            .map_or_else(String::new, |known| format!(" (${known} known)"))
    }

    fn partial_usd(&self) -> Option<Decimal> {
        self.known
            .filter(|known| self.cost_usd.is_none() && !known.is_zero())
    }

    fn include_known(&self, row: &mut Value) {
        if let Some(known) = self.partial_usd() {
            row["known_cost_usd"] = decimal_json(Some(known));
        }
    }

    /// The final stream-json line keeps this shape. Other JSON tallies also carry
    /// the named tiers and retain these short and long sums for one release.
    fn legacy_json(&self) -> Value {
        let u = &self.usage;
        json!({
            "input": u.input,
            "cache_write_5m": u.cache_writes.short(),
            "cache_write_1h": u.cache_writes.long(),
            "cache_read": u.cache_read,
            "output": u.output,
            "cost_usd": self.cost_usd.map(|c| c.to_string()),
        })
    }

    fn json(&self) -> Value {
        let mut v = self.legacy_json();
        v["cache_writes"] = json!(self.usage.cache_writes);
        v
    }
}

/// /cost needs the split before the summary combines plan records across
/// roles, and before scouts join the sidekick total. Use the same tallies,
/// including their checked arithmetic and their partial amounts.
#[derive(Default)]
struct RoleCosts {
    /// Only the background /cost worker reads a past snapshot. On reopen
    /// we need every record and must still propagate validation errors.
    at: Option<Timestamp>,
    lead_log_missing: bool,
    metered: BTreeMap<(CostRole, String), Tally>,
    rows: BTreeMap<(CostRole, String), ModelCost>,
    tasks: BTreeMap<TaskId, (CostRole, StepId)>,
    expected: BTreeSet<TaskId>,
    steps: BTreeMap<StepId, StepCost>,
    unlinked: Decimal,
    issues: BTreeSet<String>,
}

/// StepSpend is cumulative across retries and split tasks on the same step.
#[derive(Default)]
struct StepCost {
    checkpoint: Decimal,
    /// Even a zero checkpoint came from a session.
    logged: Option<Decimal>,
}

const UNREADABLE_JOURNAL: &str = "the journal is unreadable";

impl RoleCosts {
    fn journal(&mut self, journal: &[JournalRecord]) {
        for r in journal {
            if self.at.is_some_and(|at| r.ts > at) {
                break;
            }
            match &r.entry {
                JournalEntry::TaskClaimed { task, envelope, .. } => {
                    let role = if envelope.base_sha.is_none() {
                        CostRole::Scout
                    } else {
                        CostRole::Sidekick
                    };
                    self.tasks.insert(*task, (role, envelope.plan_ref.step));
                }
                // A claim can still be queued. A result needs a session of
                // its own, even if another task on this step spent nothing.
                JournalEntry::TaskResult { task, .. }
                | JournalEntry::CriticPending { task, .. }
                | JournalEntry::TaskMoved {
                    task,
                    to:
                        TaskState::Gates
                        | TaskState::CitationCheck
                        | TaskState::Delivered
                        | TaskState::Waiting,
                    ..
                }
                | JournalEntry::ScoutChecked {
                    task,
                    withdrawn: false,
                    ..
                } => {
                    self.expected.insert(*task);
                }
                JournalEntry::PlanAccessStopped { tasks, .. } => self.expected.extend(tasks),
                JournalEntry::StepSpend { step, usd } => {
                    self.steps.entry(*step).or_default().checkpoint = *usd;
                }
                _ => {}
            }
        }
    }

    fn child(&mut self, task: TaskId, model: &ModelRef, child: Option<&Summary>) {
        self.expected.remove(&task);
        let amount = child.map_or(Decimal::ZERO, |s| s.known_usd);
        let role = if let Some(&(role, step)) = self.tasks.get(&task) {
            if let Some(s) = self.steps.get_mut(&step) {
                s.logged = Some(s.logged.unwrap_or_default().saturating_add(amount));
            }
            role
        } else {
            if !self.issues.contains(UNREADABLE_JOURNAL) {
                self.issues
                    .insert("the journal is missing a task claim".into());
            }
            self.unlinked = self.unlinked.saturating_add(amount);
            CostRole::Sidekick
        };
        if let Some(child) = child {
            self.add(role, child);
        } else {
            // A missing receipt makes the model's tally partial, even if
            // another child on this route has a readable charge.
            self.metered
                .entry((role, model.to_string()))
                .or_default()
                .cost_usd = None;
        }
    }

    /// A surviving log can identify the parent even after losing meta.json.
    /// On reopen only the warning is restored. Leave budget arithmetic alone.
    fn orphan(
        &mut self,
        id: &SessionId,
        log: &[LogRecord],
        parent: &str,
        prices: &PriceTable,
        total: &mut Tally,
    ) -> Result<(), StoreError> {
        if let Some(meta) = logged_meta(log)
            && let Some(link) = meta.parent.as_ref().filter(|p| p.session == parent)
        {
            self.issues
                .insert("a sidekick session has missing or unreadable metadata".into());
            if self.at.is_some() {
                let c = Summary::from_log(id, log, prices, Some(self))?;
                self.child(link.task, &meta.model, Some(&c));
                total.absorb(&c.total);
            }
        }
        Ok(())
    }

    /// Only the displayed total gets the difference. Neither the charged
    /// amount nor the summary used by a budget check may change.
    fn display_total(&mut self, mut total: Tally) -> Charge {
        if !self.expected.is_empty() {
            self.issues.insert("a sidekick session is missing".into());
        }
        // Receipts without a claim may already be in a checkpoint. Subtract
        // them once from the combined gaps, never from the readable total.
        let mut gap = Decimal::ZERO;
        for step in self.steps.values() {
            if step.logged.is_none() {
                self.issues
                    .insert("a checkpoint has no matching sidekick session".into());
            }
            let logged = step.logged.unwrap_or_default();
            if logged != step.checkpoint {
                self.issues
                    .insert("a spend checkpoint differs from the sidekick logs".into());
            }
            if step.checkpoint > logged {
                gap = gap.saturating_add(step.checkpoint.saturating_sub(logged));
            }
        }
        if gap > self.unlinked {
            let extra = gap.saturating_sub(self.unlinked);
            total.add(&Usage::default(), Some(extra));
            self.rows.insert(
                (CostRole::Unattributed, String::new()),
                ModelCost {
                    metered: Some(Charge::Known(extra)),
                    plan: false,
                },
            );
        }
        if self.issues.is_empty() {
            total.charge()
        } else {
            Charge::Unknown(total.known)
        }
    }

    fn add(&mut self, role: CostRole, summary: &Summary) {
        for (model, tally) in &summary.models {
            self.metered
                .entry((role, model.clone()))
                .or_default()
                .absorb(tally);
        }
        for model in summary.plan_usage.keys() {
            self.rows.insert(
                (role, model.clone()),
                ModelCost {
                    metered: None,
                    plan: true,
                },
            );
        }
    }
}

#[cfg(test)]
pub(crate) fn session_cost(
    store: &SessionStore,
    id: &SessionId,
    prices: &PriceTable,
) -> Result<SessionCost, String> {
    session_cost_at(store, id, prices, Timestamp::now())
}

pub(crate) fn session_cost_at(
    store: &SessionStore,
    id: &SessionId,
    prices: &PriceTable,
    at: Timestamp,
) -> Result<SessionCost, String> {
    let mut costs = RoleCosts {
        at: Some(at),
        ..Default::default()
    };
    let s = Summary::read_session(store, id, prices, Some(&mut costs))
        .map_err(|err| err.to_string())?;
    costs.issues.extend(s.cost_issue);
    let total = costs.display_total(s.total);
    for (key, tally) in costs.metered {
        costs.rows.entry(key).or_default().metered = Some(tally.charge());
    }
    let issue = (!costs.issues.is_empty())
        .then(|| costs.issues.into_iter().collect::<Vec<_>>().join(" and "));
    Ok(SessionCost {
        total,
        rows: costs.rows,
        lead_log_missing: costs.lead_log_missing,
        stale: prices.is_stale(today()),
        issue,
    })
}

/// The tools that change files, whose failures `fusor stats` counts per model.
const EDIT_TOOLS: [&str; 3] = ["Edit", "Write", "apply_patch"];

/// A model's calls of the [`EDIT_TOOLS`] that ran, neither denied by the policy nor refused
/// at an approval prompt, and how many of them returned an error, such as a patch whose
/// context did not match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditCount {
    pub calls: u32,
    pub failures: u32,
}

/// A model turn after the first that read nothing from the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Miss {
    /// The turn's number, counting model turns from 1.
    pub turn: u32,
    /// From the end of the previous turn to the start of this one.
    pub gap_ms: i64,
    /// The request's logged tier, with legacy names resolved for this turn's model.
    pub tier: CacheTier,
    pub prefix_changed: bool,
    /// The sidekick session whose log it is in; `None` for the session itself.
    pub session: Option<SessionId>,
}

/// Requests covered by the ChatGPT plan, which have no dollar figure.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanTally {
    pub turns: u32,
    pub failed: u32,
    pub usage: Usage,
}

impl PlanTally {
    fn add(&mut self, other: &Self) {
        self.turns += other.turns;
        self.failed += other.failed;
        self.usage.add(&other.usage);
    }

    fn json(&self) -> Value {
        json!({
            "turns": self.turns,
            "failed_attempts": self.failed,
            "input": self.usage.input,
            "cache_read": self.usage.cache_read,
            "output": self.usage.output,
            "cache_writes": self.usage.cache_writes,
        })
    }
}

/// Like the result's spend, these counts span the session. Keep the last
/// active choice so even a skipped review can identify its model and depth.
#[derive(Debug, Clone, PartialEq, Default)]
struct CriticDetails {
    model: Option<ModelRef>,
    depth: Depth,
    on_plan: bool,
    rounds: usize,
    attempts: usize,
    omissions: Vec<String>,
    skip_reasons: Vec<String>,
    failure_reasons: Vec<String>,
    findings: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Joins {
    joined: u32,
    waited_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct CompactionWaits {
    completed: u32,
    installed_without_wait: u32,
    threshold: Joins,
    overflow: Joins,
    requested: Joins,
}

impl CompactionWaits {
    /// Called once per validated background ending, including unused work.
    fn finish(
        &mut self,
        disposition: Option<CompactionDisposition>,
        reason: Option<CompactionReason>,
        waited_ms: Option<u64>,
    ) {
        // A cancelled stream may have cost a wait without ever finishing.
        self.completed += u32::from(disposition != Some(CompactionDisposition::Cancelled));
        let installed = disposition.is_none();
        let Some((reason, ms)) = reason.zip(waited_ms) else {
            self.installed_without_wait += u32::from(installed);
            return;
        };
        let joins = match reason {
            CompactionReason::Threshold => &mut self.threshold,
            CompactionReason::Overflow => &mut self.overflow,
            CompactionReason::Requested => &mut self.requested,
        };
        joins.joined += 1;
        joins.waited_ms = joins.waited_ms.saturating_add(ms);
    }

    fn rows(&self) -> [(&'static str, &Joins); 3] {
        [
            ("threshold", &self.threshold),
            ("overflow", &self.overflow),
            ("requested", &self.requested),
        ]
    }
}

/// What a session's log says about its usage and cost.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    /// Metered usage per model as requested, keyed `provider:model`.
    pub models: BTreeMap<String, Tally>,
    /// Plan records are tallied separately, even for a model used both ways.
    pub plan_usage: BTreeMap<String, PlanTally>,
    /// The log was unreadable but the run meter saw plan work.
    pub plan_unread: bool,
    /// The lead session's own part of `models`.
    pub lead_models: BTreeMap<String, Tally>,
    /// The sidekick sessions' part of `models`.
    pub sidekick_models: BTreeMap<String, Tally>,
    /// The critic's part of each tally, even when another role used the same model.
    pub critic_models: BTreeMap<String, Tally>,
    pub critic_plan_usage: BTreeMap<String, PlanTally>,
    critic: CriticDetails,
    pub total: Tally,
    /// The priced portion of the total, even when some attempts are unknown.
    pub known_usd: Decimal,
    /// Why the total is incomplete, if a price or session was missing.
    pub cost_issue: Option<String>,
    /// Completed lead and sidekick turns. Critic attempts are reported separately.
    pub turns: u32,
    /// Edit calls and failures per model, keyed as `models`.
    pub edits: BTreeMap<String, EditCount>,
    /// Misses explained by an expired cache or a changed prefix.
    pub cold_resumes: Vec<Miss>,
    /// Same-prefix misses inside the TTL or with no stated lifetime.
    pub unexpected_misses: Vec<Miss>,
    /// The first tier outside the model's family in each affected log.
    unexpected_tiers: BTreeMap<SessionId, CacheTier>,
    /// Whether this was read from the log. If not, only `total.cost_usd` is known, and
    /// the counts and per-model figures are not.
    pub logged: bool,
    /// The sidekick sessions' spend: `None` when one of them, or a session that may be one,
    /// cannot be read.
    pub sidekick_usd: Option<Decimal>,
    /// The sidekick sessions summed in.
    pub children: usize,
    /// Sessions made after this one whose meta cannot be read: each may be one of its
    /// sidekick sessions, so the spend is unknown while any is listed.
    pub unreadable: Vec<SessionId>,
    /// Spend on attempts that ended rejected, failed, cancelled or abandoned, and on
    /// abandoned takeovers; `None` for a session that never delegated, or when unknown.
    pub wasted_usd: Option<Decimal>,
    /// Delegated plan steps over plan steps; `None` without a plan.
    pub delegation_share: Option<f64>,
    /// Tasks the lead started against the router's advice (`RouterOverride`); `None` for a
    /// session that never delegated.
    pub router_overrides: Option<u32>,
    /// The lead's compactions whose summary replaced its history.
    pub compactions: u32,
    /// Compactions started whose summary was rejected or failed.
    pub compactions_failed: u32,
    /// The cost of every summary turn and billed failed summary attempt, accepted or not;
    /// `None` when one of them has no price.
    pub compaction_usd: Option<Decimal>,
    compaction_waits: CompactionWaits,
}

/// Read the same prefix even if the worker was delayed or a critic
/// finished between reads. Keep sequence numbers intact.
fn through(log: &mut Vec<LogRecord>, at: Option<Timestamp>) {
    if let Some(at) = at
        && let Some(end) = log.iter().position(|r| r.ts > at)
    {
        log.truncate(end);
    }
}

impl Summary {
    /// Each metered turn counts at the `cost_usd` it logged. A failed attempt that was
    /// billed (a `ProviderError` with usage) is priced at its requested model, falling
    /// back to the current lead model. A missing price leaves the cost unknown.
    fn from_log(
        id: &SessionId,
        records: &[LogRecord],
        prices: &PriceTable,
        mut costs: Option<&mut RoleCosts>,
    ) -> Result<Self, StoreError> {
        let mut s = Self {
            logged: true,
            compaction_usd: Some(Decimal::ZERO),
            ..Self::default()
        };
        let mut requested = None;
        let mut legacy_starts = 0u32;
        let mut legacy_installs = 0;
        let mut prev: Option<(Timestamp, String)> = None;
        // The model whose turn made the calls that follow, and the edit calls not yet
        // answered with the model that made each.
        let mut caller: Option<String> = None;
        let mut pending: BTreeMap<String, String> = BTreeMap::new();
        for row in fusor_agent::classify_compactions(records) {
            // Only /cost can skip a broken compaction record. Resume and
            // headless stats still require a valid log throughout.
            if row.is_err()
                && let Some(rows) = costs.as_deref_mut().filter(|r| r.at.is_some())
            {
                rows.issues
                    .insert(format!("a record in session {id} is unreadable"));
                continue;
            }
            let (record, info) = row?;
            match &record.event {
                LogEvent::CriticChanged {
                    model: Some(model),
                    depth,
                    payer,
                    ..
                } => {
                    s.critic.model = Some(model.clone());
                    s.critic.depth = *depth;
                    s.critic.on_plan = *payer == Some(Access::Plan);
                }
                LogEvent::CriticSkipped { reason, .. } => {
                    s.critic.skip_reasons.push(reason.clone())
                }
                LogEvent::CriticRequested { request } => {
                    s.critic.model = Some(request.model.clone());
                    s.critic.depth = request.depth;
                    s.critic.on_plan = request.access == Access::Plan;
                    s.critic.attempts += 1;
                    // Retries reuse the same round and evidence.
                    if request.attempt == 1 {
                        s.critic.rounds += 1;
                        s.critic
                            .omissions
                            .extend(request.omissions.lines().map(str::to_owned));
                    }
                }
                LogEvent::ToolCall {
                    id, name, decision, ..
                } if EDIT_TOOLS.contains(&name.as_str())
                    && !matches!(decision, fusor_protocol::Decision::Deny { .. }) =>
                {
                    let key = caller.clone().unwrap_or_else(|| {
                        let model = requested.as_ref().map(|m: &ModelRef| m.model.as_str());
                        model_key(requested.as_ref(), model.unwrap_or_default())
                    });
                    s.edits.entry(key.clone()).or_default().calls += 1;
                    pending.insert(id.clone(), key);
                }
                LogEvent::ToolResult {
                    id,
                    is_error,
                    content,
                    ..
                } => {
                    // An ask that was refused never ran: it is not an edit call at all.
                    if let Some(key) = pending.remove(id)
                        && *is_error
                    {
                        let e = s.edits.entry(key).or_default();
                        if fusor_agent::refused(content) {
                            e.calls = e.calls.saturating_sub(1);
                        } else {
                            e.failures += 1;
                        }
                    }
                }
                LogEvent::SessionStarted { meta } => {
                    let family = cache::family(meta.model.provider, &meta.model.model);
                    s.logged_tier(id, family, meta.cache_tier);
                    requested = Some(meta.model.clone());
                }
                LogEvent::SessionResumed { model, .. }
                | LogEvent::ModelSwitch {
                    role: AgentRole::Lead,
                    to: model,
                    ..
                } => requested = Some(model.clone()),
                LogEvent::CompactionStarted { model: None, .. } => legacy_starts += 1,
                LogEvent::HistoryReplaced {
                    id,
                    join_reason,
                    waited_ms,
                    ..
                } => {
                    s.compactions += 1;
                    legacy_installs += u32::from(id.is_none());
                    if info.background {
                        s.compaction_waits.finish(None, *join_reason, *waited_ms);
                    }
                }
                LogEvent::CompactionClosed {
                    disposition,
                    join_reason,
                    waited_ms,
                    ..
                } => {
                    if matches!(
                        disposition,
                        CompactionDisposition::Failed | CompactionDisposition::Rejected
                    ) {
                        s.compactions_failed += 1;
                    }
                    if info.background {
                        s.compaction_waits
                            .finish(Some(*disposition), *join_reason, *waited_ms);
                    }
                }
                LogEvent::ModelTurn {
                    model,
                    request,
                    usage,
                    cost_usd,
                    duration_ms,
                    billing,
                    ..
                } => {
                    s.turns += 1;
                    let key = model_key(info.model.or(requested.as_ref()), model);
                    let tier = if billing.is_some() {
                        let tally = s.plan_usage.entry(key.clone()).or_default();
                        tally.turns += 1;
                        tally.usage.add(usage);
                        request.cache_tier
                    } else {
                        if info.summary.is_some() {
                            s.compaction_usd =
                                s.compaction_usd.and_then(|c| c.checked_add(*cost_usd));
                        }
                        let family = row_family(&key);
                        let tier = s.logged_tier(id, family, request.cache_tier);
                        s.add(id, &key, family, usage, Some(*cost_usd));
                        tier
                    };
                    // A background completion can fall between a call and its log
                    // entry. It also tells us nothing about the foreground cache gap.
                    if info.background {
                        continue;
                    }
                    caller = Some(key);
                    // A duration too large to subtract leaves the start unknown, and no miss
                    // is classified for the turn.
                    let started = i64::try_from(*duration_ms)
                        .ok()
                        .map(SignedDuration::milliseconds)
                        .and_then(|d| record.ts.checked_sub(d));
                    if let Some((ended, prefix)) = &prev
                        && let Some(started) = started
                        && usage.cache_read == 0
                    {
                        let miss = Miss {
                            session: None,
                            turn: s.turns,
                            gap_ms: i64::try_from((started - *ended).whole_milliseconds().max(0))
                                .expect("a timestamp difference in milliseconds fits i64"),
                            tier,
                            prefix_changed: *prefix != request.prefix.sha256,
                        };
                        if miss.prefix_changed
                            || tier
                                .lifetime()
                                .is_some_and(|ttl| miss.gap_ms as u128 >= ttl.as_millis())
                        {
                            s.cold_resumes.push(miss);
                        } else {
                            s.unexpected_misses.push(miss);
                        }
                    }
                    prev = Some((record.ts, request.prefix.sha256.clone()));
                }
                LogEvent::ProviderError {
                    class,
                    model,
                    usage,
                    billing,
                    ..
                } => {
                    let model = info.model.or(model.as_ref()).or(requested.as_ref());
                    let key = model_key(model, model.map_or("", |m| &m.model));
                    if billing.is_some() {
                        let tally = s.plan_usage.entry(key).or_default();
                        if !matches!(class, ErrorClass::PlanLimit | ErrorClass::SignInEnded) {
                            tally.failed += 1;
                        }
                        if let Some(usage) = usage {
                            tally.usage.add(usage);
                        }
                        continue;
                    }
                    let Some(usage) = usage else { continue };
                    let cost = model
                        .and_then(|m| prices.lookup_ref(m))
                        .map(|p| turn_cost(p, usage));
                    s.add(id, &key, row_family(&key), usage, cost);
                    if info.summary.is_some() {
                        s.compaction_usd = s
                            .compaction_usd
                            .zip(cost)
                            .and_then(|(a, b)| a.checked_add(b));
                    }
                }
                _ => {}
            }
        }
        s.compactions_failed += legacy_starts.saturating_sub(legacy_installs);
        Ok(s)
    }

    /// Use each receipt's recorded charge. It belongs to the requested model,
    /// even if a different model or payer is now in use.
    fn critic_usage(
        id: &SessionId,
        log: &[LogRecord],
        details: &mut CriticDetails,
        live: bool,
    ) -> Self {
        let mut s = Self::default();
        for receipt in fusor_agent::critic_receipts(log) {
            let LogEvent::CriticFinished {
                request,
                usage,
                cost_usd,
                billing,
                outcome,
                ..
            } = &receipt.event
            else {
                continue;
            };
            // A missing link must not hide a known charge or assign it to the lead.
            let key = match log.get(*request as usize).map(|r| &r.event) {
                Some(LogEvent::CriticRequested { request }) => request.model.to_string(),
                _ => "unknown".to_owned(),
            };
            let success = match outcome {
                Outcome::Findings(items) => {
                    details.findings += items.len();
                    true
                }
                Outcome::Failure(reason) => {
                    details.failure_reasons.push(reason.clone());
                    false
                }
            };
            if billing.is_none() && cost_usd.is_none() && usage.is_none() {
                s.cost_issue
                    .get_or_insert_with(|| "a metered critic attempt reported no usage".into());
            }
            let usage = usage.unwrap_or_default();
            if billing.is_some() {
                let tally = s.plan_usage.entry(key).or_default();
                tally.turns += u32::from(success);
                tally.failed += u32::from(!success);
                tally.usage.add(&usage);
            } else {
                s.add(id, &key, row_family(&key), &usage, *cost_usd);
            }
        }
        // Match the interruption receipt that resume will write. Before
        // then the request is the only durable evidence of model and payer.
        for (_, request) in fusor_agent::unfinished_critic_requests(log, live) {
            details.failure_reasons.push("interrupted".into());
            let key = request.model.to_string();
            if request.access == Access::Plan {
                s.plan_usage.entry(key).or_default().failed += 1;
            } else {
                s.cost_issue
                    .get_or_insert_with(|| "a metered critic attempt has no receipt".into());
                s.add(id, &key, row_family(&key), &Usage::default(), None);
            }
        }
        s
    }

    /// The lead session `id` with its sidekick sessions (Ruling 35): each log is summed as
    /// [`Summary::from_log`] sums it, so a failed attempt is priced at its own model
    /// and cache misses are found within each log. A sidekick log that cannot be read,
    /// or a session made after the lead whose meta cannot be read, leaves the costs unknown.
    /// Wasted spend and the delegation share come from the lead's journal.
    pub fn from_session(
        store: &SessionStore,
        id: &SessionId,
        prices: &PriceTable,
    ) -> Result<Self, StoreError> {
        Self::read_session(store, id, prices, None)
    }

    fn read_session(
        store: &SessionStore,
        id: &SessionId,
        prices: &PriceTable,
        costs: Option<&mut RoleCosts>,
    ) -> Result<Self, StoreError> {
        let at = costs.as_ref().and_then(|c| c.at);
        let read = || match store.read_log(id) {
            Ok(mut log) => {
                through(&mut log, at);
                Ok(log)
            }
            // The missing start below will flag the loss. Keep reading
            // the other sessions even when this entire log is gone.
            Err(_) if at.is_some() => Ok(Vec::new()),
            Err(e) => Err(e),
        };
        let mut log = read()?;
        let live = loop {
            if fusor_agent::unfinished_critic_requests(&log, false)
                .next()
                .is_none()
            {
                break false;
            }
            if store.is_live(id)? {
                break true;
            }
            // The writer may have finished and released the lock since the
            // first read. Check for a late receipt before declaring a crash.
            let newer = read()?;
            if newer.len() == log.len() {
                break false;
            }
            log = newer;
        };
        Self::summarize(store, id, prices, &log, live, costs)
    }

    /// The caller owns the lock but hasn't started a new run yet. Return the
    /// display warning separately from the summary used to enforce a cap.
    pub(crate) fn for_reopen(
        store: &SessionStore,
        id: &SessionId,
        prices: &PriceTable,
    ) -> Result<(Self, bool), StoreError> {
        let mut costs = RoleCosts::default();
        let log = store.read_log(id)?;
        let s = Self::summarize(store, id, prices, &log, false, Some(&mut costs))?;
        let partial = matches!(costs.display_total(s.total.clone()), Charge::Unknown(_));
        Ok((s, partial))
    }

    fn summarize(
        store: &SessionStore,
        id: &SessionId,
        prices: &PriceTable,
        lead_log: &[LogRecord],
        live: bool,
        mut costs: Option<&mut RoleCosts>,
    ) -> Result<Self, StoreError> {
        let at = costs.as_ref().and_then(|c| c.at);
        let mut s = Self::from_log(id, lead_log, prices, costs.as_deref_mut())?;
        let critic = Self::critic_usage(id, lead_log, &mut s.critic, live);
        // Snapshot the lead's own rows before combining the roles by model.
        if let Some(rows) = &mut costs {
            rows.add(CostRole::Lead, &s);
            rows.add(CostRole::Critic, &critic);
            if logged_meta(lead_log).is_none() {
                // Both roles write here. Receipts since a resume establish
                // only part of their spend. Children have separate logs.
                rows.lead_log_missing = true;
                for tally in rows.metered.values_mut() {
                    tally.cost_usd = None;
                }
                rows.issues
                    .insert("the lead log is missing, incomplete or unreadable".into());
            }
        }
        s.lead_models = s.models.clone();
        s.absorb_usage(&critic);
        s.critic_models = critic.models;
        s.critic_plan_usage = critic.plan_usage;
        s.sidekick_usd = Some(Decimal::ZERO);
        let mut spend: Spend = BTreeMap::new();
        let listed = store.sessions();
        if let Some(rows) = &mut costs {
            match store.read_journal(id) {
                Ok(journal) => rows.journal(&journal),
                Err(_) => {
                    rows.issues.insert(UNREADABLE_JOURNAL.into());
                }
            }
        }
        let unlisted = listed.is_err();
        match listed {
            Ok(list) => {
                // A child is made after its lead, so only a later unreadable session may be one.
                s.unreadable = list
                    .unreadable_ids()
                    .into_iter()
                    .filter(|u| u > id)
                    .collect();
                let parent = id.to_string();
                if let Some(rows) = &mut costs {
                    if !list.sessions.iter().any(|(sid, _)| sid == id) {
                        rows.issues
                            .insert("the lead session metadata is missing or unreadable".into());
                    }
                    for child in list.orphan_logs.iter().chain(&s.unreadable) {
                        if child != id
                            && let Ok(mut log) = store.read_log(child)
                        {
                            through(&mut log, at);
                            rows.orphan(child, &log, &parent, prices, &mut s.total)?;
                        }
                    }
                }
                for (child, meta) in list.sessions {
                    let Some(link) = meta.parent.filter(|p| p.session == parent) else {
                        continue;
                    };
                    if at.is_some_and(|at| meta.created_at > at) {
                        continue;
                    }
                    let (attempt, cost) = match store.read_log(&child) {
                        Ok(mut records) => {
                            // Metadata can precede SessionStarted. Check the start
                            // before the cutoff makes this look like a lost log.
                            if let Some(start) = records.first()
                                && at.is_some_and(|at| start.ts > at)
                                && let LogEvent::SessionStarted { meta } = &start.event
                                && meta.parent.as_ref() == Some(&link)
                            {
                                continue;
                            }
                            through(&mut records, at);
                            let c = Self::from_log(&child, &records, prices, costs.as_deref_mut())?;
                            let attempt = logged_meta(&records)
                                .and_then(|m| m.parent.as_ref())
                                .map(|p| (p.task, p.attempt));
                            if let Some(rows) = &mut costs {
                                if attempt.is_none() {
                                    rows.issues
                                        .insert("a sidekick log is missing or incomplete".into());
                                }
                                rows.child(
                                    link.task,
                                    &meta.model,
                                    (!records.is_empty()).then_some(&c),
                                );
                            }
                            s.absorb(&child, &c);
                            (attempt, c.total.cost_usd)
                        }
                        Err(_) => {
                            let why = format!("the log of sidekick {child} is unreadable");
                            if let Some(rows) = &mut costs {
                                rows.issues.insert(why.clone());
                                rows.child(link.task, &meta.model, None);
                            }
                            s.cost_issue.get_or_insert(why);
                            (None, None)
                        }
                    };
                    s.children += 1;
                    s.sidekick_usd = s.sidekick_usd.zip(cost).and_then(|(a, b)| a.checked_add(b));
                    if cost.is_none() {
                        s.total.cost_usd = None;
                    }
                    spend.insert(child, (attempt, cost));
                }
            }
            Err(_) => {
                s.cost_issue = Some("the sidekick sessions could not be listed".into());
                s.sidekick_usd = None;
                s.total.cost_usd = None;
            }
        }
        if let Some(newer) = s.unreadable.first() {
            s.cost_issue = Some(format!(
                "the metadata of newer session {newer} is unreadable"
            ));
            s.sidekick_usd = None;
            s.total.cost_usd = None;
        }
        if costs.is_none()
            && let Ok(journal) = store.read_journal(id)
        {
            s.delegation_share = delegation_share(&journal);
            s.router_overrides = router_overrides(&journal);
            s.wasted_usd = wasted(&journal, lead_log, &spend, prices);
        }
        // Sessions that could not be listed, or that may be unread children, may hold wasted
        // spend: unknown, never a figure from the sessions that were read.
        if unlisted || !s.unreadable.is_empty() {
            s.wasted_usd = None;
        }
        Ok(s)
    }

    fn absorb_usage(&mut self, c: &Summary) {
        for (model, t) in &c.models {
            self.models.entry(model.clone()).or_default().absorb(t);
        }
        for (model, t) in &c.plan_usage {
            self.plan_usage.entry(model.clone()).or_default().add(t);
        }
        self.total.absorb(&c.total);
        self.known_usd = self.known_usd.saturating_add(c.known_usd);
        if self.cost_issue.is_none() {
            self.cost_issue.clone_from(&c.cost_issue);
        }
        self.turns += c.turns;
        for (&id, &tier) in &c.unexpected_tiers {
            self.unexpected_tiers.entry(id).or_insert(tier);
        }
    }

    /// Adds a sidekick session's summary: its spend per model, its turns and its misses.
    fn absorb(&mut self, child: &SessionId, c: &Summary) {
        self.absorb_usage(c);
        for (model, t) in &c.models {
            self.sidekick_models
                .entry(model.clone())
                .or_default()
                .absorb(t);
        }
        for (model, e) in &c.edits {
            let mine = self.edits.entry(model.clone()).or_default();
            mine.calls += e.calls;
            mine.failures += e.failures;
        }
        let mark = |m: &Miss| Miss {
            session: Some(*child),
            ..m.clone()
        };
        self.cold_resumes.extend(c.cold_resumes.iter().map(mark));
        self.unexpected_misses
            .extend(c.unexpected_misses.iter().map(mark));
    }

    /// What is known when the log could not be read: the spend the session counted.
    pub fn unread(spend_usd: Decimal, on_plan: bool) -> Self {
        Self {
            plan_unread: on_plan,
            known_usd: spend_usd,
            total: Tally {
                usage: Usage::default(),
                cost_usd: Some(spend_usd),
                known: Some(spend_usd),
            },
            ..Self::default()
        }
    }

    pub fn has_plan(&self) -> bool {
        self.plan_unread || !self.plan_usage.is_empty()
    }

    pub fn plan_turns(&self) -> u32 {
        self.plan_usage.values().map(|t| t.turns).sum()
    }

    pub fn critic_plan_lines(&self) -> impl Iterator<Item = String> {
        self.critic_plan_usage.iter().map(|(model, t)| {
            let turns = t.turns;
            let unit = if turns == 1 { "turn" } else { "turns" };
            format!(
                "critic {model} on your ChatGPT plan ({turns} {unit}, {} input tokens, {} output tokens)",
                t.usage.prompt_tokens(), t.usage.output
            )
        })
    }

    /// The known session subtotal when an incomplete critic charge leaves
    /// the full metered amount unknown, even on a shared model.
    pub fn partial_with_critic(&self) -> Option<Decimal> {
        self.total
            .partial_usd()
            .filter(|_| self.critic_models.values().any(|t| t.cost_usd.is_none()))
    }

    pub fn critic_json(&self) -> Option<Value> {
        let d = &self.critic;
        let model = d.model.as_ref()?;
        let mut metered = Tally::default();
        for tally in self.critic_models.values() {
            metered.absorb(tally);
        }
        let mut plan = PlanTally::default();
        for tally in self.critic_plan_usage.values() {
            plan.add(tally);
        }
        let mut result = json!({
            "model": model.to_string(),
            "depth": d.depth,
            "rounds": d.rounds,
            "attempts": d.attempts,
            "omissions": d.omissions,
            "skip_reasons": d.skip_reasons,
            "failure_reasons": d.failure_reasons,
            "findings": d.findings,
        });
        if !self.critic_plan_usage.is_empty() {
            result["plan_usage"] = plan.json();
        }
        if self.critic_models.is_empty() && (d.on_plan || !self.critic_plan_usage.is_empty()) {
            result["billing"] = json!("plan");
            result["usage"] = json!(plan.usage);
        } else {
            result["usage"] = json!(metered.usage);
            result["cost_usd"] = decimal_json(metered.cost_usd);
            metered.include_known(&mut result);
        }
        Some(result)
    }

    /// Old logs used Anthropic's names for every model's short and long tiers.
    /// Keep any other unexpected tier as logged so totals still account for it.
    fn logged_tier(&mut self, id: &SessionId, family: TierFamily, tier: CacheTier) -> CacheTier {
        if matches!(tier, CacheTier::M5 | CacheTier::H1) {
            return family.resolve(tier.intent());
        }
        if !family.tiers().contains(&tier) {
            self.unexpected_tiers.entry(*id).or_insert(tier);
        }
        tier
    }

    fn add(
        &mut self,
        id: &SessionId,
        model: &str,
        family: TierFamily,
        usage: &Usage,
        cost: Option<Decimal>,
    ) {
        // Resolve names only for display, after pricing the original usage. Multiple
        // names can land on the same tier, particularly on a single-tier model.
        let mut writes = fusor_protocol::CacheWrites::default();
        for (tier, count) in usage.cache_writes.iter() {
            writes.add(self.logged_tier(id, family, tier), count);
        }
        let usage = Usage {
            cache_writes: writes,
            ..*usage
        };
        self.models
            .entry(model.to_owned())
            .or_default()
            .add(&usage, cost);
        self.total.add(&usage, cost);
        if let Some(cost) = cost {
            self.known_usd = self.known_usd.saturating_add(cost);
        } else {
            self.cost_issue
                .get_or_insert_with(|| "a billed failure has no model price".into());
        }
    }

    /// Each model's tally, with its edit calls and failures beside it.
    pub fn models_json(&self, with_tiers: bool) -> Value {
        self.models
            .iter()
            .map(|(m, t)| {
                let mut v = if with_tiers {
                    t.json()
                } else {
                    t.legacy_json()
                };
                if self
                    .critic_models
                    .get(m)
                    .is_some_and(|c| c.cost_usd.is_none())
                {
                    t.include_known(&mut v);
                }
                let e = self.edits.get(m).copied().unwrap_or_default();
                v["edit_calls"] = json!(e.calls);
                v["edit_failures"] = json!(e.failures);
                (m.clone(), v)
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    /// Edits belong to the model. Only report them here if it has no metered row.
    pub fn plan_json(&self) -> Value {
        let mut rows = json!({});
        for (model, t) in &self.plan_usage {
            let mut row = t.json();
            if !self.models.contains_key(model) {
                let edits = self.edits.get(model).copied().unwrap_or_default();
                row["edit_calls"] = json!(edits.calls);
                row["edit_failures"] = json!(edits.failures);
            }
            rows[model] = row;
        }
        rows
    }

    /// Each provider's subtotal of `models`, by the provider named in the key.
    pub fn providers(&self) -> BTreeMap<String, Tally> {
        let mut out: BTreeMap<String, Tally> = BTreeMap::new();
        for (key, t) in &self.models {
            let provider = key.split_once(':').map_or(key.as_str(), |(p, _)| p);
            out.entry(provider.to_owned()).or_default().absorb(t);
        }
        out
    }
}

/// A model's key in a summary: `provider:model`, at the provider of the session's
/// requested model. A log with no `SessionStarted` is an Anthropic one (Ruling P2).
fn model_key(requested: Option<&ModelRef>, model: &str) -> String {
    let provider = requested.map_or(ProviderId::Anthropic, |m| m.provider);
    format!("{provider}:{model}")
}

/// Each sidekick session's task and attempt, when its log says, and its spend, when known.
type Spend = BTreeMap<SessionId, (Option<(TaskId, u8)>, Option<Decimal>)>;

fn logged_meta(records: &[LogRecord]) -> Option<&SessionMeta> {
    records.iter().find_map(|r| match &r.event {
        LogEvent::SessionStarted { meta } => Some(meta),
        _ => None,
    })
}

/// A lead may have recorded permission modes before starting delegation.
fn delegated(journal: &[JournalRecord]) -> bool {
    journal.iter().any(|r| {
        matches!(
            r.entry,
            JournalEntry::SessionInit { .. } | JournalEntry::ScoutInit { .. }
        )
    })
}

/// Delegated plan steps over plan steps; `None` for a session that never delegated or has
/// no plan.
fn delegation_share(journal: &[JournalRecord]) -> Option<f64> {
    if !delegated(journal) {
        return None;
    }
    let mut steps = 0usize;
    let mut claimed = BTreeSet::new();
    for r in journal {
        match &r.entry {
            JournalEntry::Plan {
                entry: PlanEntry::Add { .. },
            } => steps += 1,
            JournalEntry::TaskClaimed { envelope, .. } => {
                claimed.insert(envelope.plan_ref.step);
            }
            _ => {}
        }
    }
    (steps > 0).then(|| claimed.len() as f64 / steps as f64)
}

/// Tasks started against the router's advice; `None` for a session that never delegated.
fn router_overrides(journal: &[JournalRecord]) -> Option<u32> {
    delegated(journal).then(|| {
        journal
            .iter()
            .filter(|r| matches!(r.entry, JournalEntry::RouterOverride { .. }))
            .count() as u32
    })
}

/// Spend that bought nothing kept:
///
/// - each sidekick attempt whose task used it up: a gate failure or a rejection moved the
///   task on with its `attempt` count (the attempts used) at or past the attempt's number,
///   whether a new attempt or a takeover followed (PR #57 G4);
/// - each attempt a later session of the same task and attempt replaced (a restart);
/// - each attempt whose task ended Cancelled or Abandoned;
/// - the lead's billed requests, completed or failed, that ended inside a takeover the lead
///   abandoned, a failed one priced at the lead's model as [`Summary::from_log`] prices it
///   (PR #57 G5).
///
/// `None` for a session that never delegated, and whenever a part of it is unknown: an
/// attempt's task or spend, or a failed request's price. It is never a known figure below
/// the truth.
fn wasted(
    journal: &[JournalRecord],
    lead_log: &[LogRecord],
    spend: &Spend,
    prices: &PriceTable,
) -> Option<Decimal> {
    if !delegated(journal) {
        return None;
    }
    // A sidekick session whose task, attempt or spend is unknown may be wasted spend: the
    // figure is unknown, never smaller (PR #57 G2).
    // Session ids are in creation order. Only the last session of each
    // attempt survived its restarts.
    let mut latest = BTreeMap::new();
    for (id, (attempt, cost)) in spend {
        (*cost)?;
        latest.insert((*attempt)?, id);
    }
    // Each task's last state and the attempts it used.
    let mut last: BTreeMap<TaskId, TaskState> = BTreeMap::new();
    let mut used: BTreeMap<TaskId, u8> = BTreeMap::new();
    // Each abandoned takeover, as the times it started and ended.
    let mut takeover_from: BTreeMap<TaskId, Timestamp> = BTreeMap::new();
    let mut abandoned: Vec<(Timestamp, Timestamp)> = Vec::new();
    for r in journal {
        if let JournalEntry::TaskMoved {
            task,
            from,
            to,
            attempt,
            ..
        } = &r.entry
        {
            last.insert(*task, *to);
            let a = used.entry(*task).or_default();
            *a = (*a).max(*attempt);
            if *to == TaskState::Takeover && *from != TaskState::TakeoverGates {
                takeover_from.insert(*task, r.ts);
            }
            if *to == TaskState::Abandoned
                && matches!(from, TaskState::Takeover | TaskState::TakeoverGates)
                && let Some(start) = takeover_from.remove(task)
            {
                abandoned.push((start, r.ts));
            }
        }
    }
    let mut total = Some(Decimal::ZERO);
    for (id, (attempt, cost)) in spend {
        let Some((task, n)) = attempt else {
            continue;
        };
        // The session's attempt number is one more than the attempts used before it.
        let used_up = used.get(task).is_some_and(|u| u >= n);
        let restarted = latest[&(*task, *n)] != id;
        let ended = matches!(
            last.get(task),
            Some(TaskState::Cancelled | TaskState::Abandoned)
        );
        if used_up || restarted || ended {
            total = total.zip(*cost).and_then(|(a, b)| a.checked_add(b));
        }
    }
    let in_takeover = |ts: &Timestamp| abandoned.iter().any(|(s, e)| ts > s && ts <= e);
    let mut requested = None;
    for record in lead_log {
        let cost = match &record.event {
            LogEvent::SessionStarted { meta } => {
                requested = Some(&meta.model);
                continue;
            }
            LogEvent::SessionResumed { model: m, .. }
            | LogEvent::ModelSwitch {
                role: AgentRole::Lead,
                to: m,
                ..
            } => {
                requested = Some(m);
                continue;
            }
            LogEvent::ModelTurn {
                cost_usd,
                billing: None,
                ..
            } if in_takeover(&record.ts) => Some(*cost_usd),
            LogEvent::ProviderError {
                model,
                usage: Some(usage),
                billing: None,
                ..
            } if in_takeover(&record.ts) => model
                .as_ref()
                .or(requested)
                .and_then(|m| prices.lookup_ref(m))
                .map(|p| turn_cost(p, usage)),
            _ => continue,
        };
        total = total.zip(cost).and_then(|(a, b)| a.checked_add(b));
    }
    total
}

/// The price table: built-in, with `prices.json` in the Fusor home over it.
pub fn prices(fusor_dir: &std::path::Path) -> Result<PriceTable, String> {
    load_price_table(BUILTIN_PRICES, Some(&fusor_dir.join("prices.json")))
        .map_err(|e| e.to_string())
}

/// Today's date, which judges whether the price table is stale. A test build takes it from
/// `FUSOR_TEST_TODAY` (`YYYY-MM-DD`) when set.
pub fn today() -> Date {
    #[cfg(feature = "test-util")]
    if let Some(d) = std::env::var("FUSOR_TEST_TODAY")
        .ok()
        .and_then(|v| fusor_protocol::timestamp::parse_date(&v).ok())
    {
        return d;
    }
    Timestamp::now().utc_date()
}

/// `{"as_of": ..., "stale": ...}` for the price table today.
pub fn prices_json(prices: &PriceTable) -> Value {
    json!({
        "as_of": prices.as_of.to_string(),
        "stale": prices.is_stale(today()),
    })
}

/// `as of <date>`, with `(estimate may be stale)` once the table is old.
pub fn prices_as_of(prices: &PriceTable) -> String {
    let stale = if prices.is_stale(today()) {
        " (estimate may be stale)"
    } else {
        ""
    };
    format!("as of {}{stale}", prices.as_of)
}

pub fn run(session: &str, as_json: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let fusor_dir = &launch.paths.fusor_dir;
    let id = if session == "last" {
        match last_session(fusor_dir) {
            Ok(Some(id)) => id,
            Ok(None) => {
                eprintln!("fusor: no sessions in {}", fusor_dir.display());
                return exit::FAILED;
            }
            Err(e) => {
                eprintln!("fusor: finding the last session: {e}");
                return exit::FAILED;
            }
        }
    } else {
        match SessionId::from_str(session) {
            Ok(id) => id,
            Err(_) => {
                eprintln!("fusor: {session:?} is not a session id or `last`");
                return exit::USAGE;
            }
        }
    };
    let prices = match prices(fusor_dir) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fusor: {e}");
            return exit::FAILED;
        }
    };
    let summary =
        match SessionStore::open(fusor_dir).and_then(|s| Summary::from_session(&s, &id, &prices)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("fusor: session {id}: {e}");
                return exit::FAILED;
            }
        };
    if as_json {
        println!("{:#}", stats_json(&id, &summary, &prices));
    } else {
        print!("{}", stats_text(&id, &summary, &prices));
    }
    exit::OK
}

/// The most recent lead session (Ruling 35): never a sidekick session.
fn last_session(fusor_dir: &std::path::Path) -> Result<Option<SessionId>, StoreError> {
    if !fusor_dir.join("sessions").is_dir() {
        return Ok(None);
    }
    SessionStore::open(fusor_dir)?.latest_lead()
}

fn miss_json(m: &Miss, with_prefix: bool) -> Value {
    let mut v = json!({
        "turn": m.turn,
        "gap_secs": m.gap_ms / 1000,
        "ttl": m.tier.lifetime().map(|_| m.tier.as_str()),
    });
    if with_prefix {
        v["prefix_changed"] = json!(m.prefix_changed);
    }
    if let Some(s) = &m.session {
        v["session"] = json!(s.to_string());
    }
    v
}

fn decimal_json(d: Option<Decimal>) -> Value {
    d.map_or(Value::Null, |d| json!(d.to_string()))
}

fn stats_json(id: &SessionId, s: &Summary, prices: &PriceTable) -> Value {
    let providers = s.providers();
    let mut stats = json!({
        "session_id": id.to_string(),
        "turns": s.turns,
        "models": s.models_json(true),
        // Each provider's subtotal.
        "providers": providers.iter()
            .map(|(p, t)| (p.clone(), t.json()))
            .collect::<serde_json::Map<_, _>>(),
        "total": s.total.json(),
        "cold_resumes": {
            "count": s.cold_resumes.len(),
            "turns": s.cold_resumes.iter().map(|m| miss_json(m, true)).collect::<Value>(),
        },
        "unexpected_misses": s.unexpected_misses.iter().map(|m| miss_json(m, false)).collect::<Value>(),
        "child_sessions": s.children,
        "unreadable_sessions": s.unreadable.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "sidekick_usd": decimal_json(s.sidekick_usd),
        "wasted_spend_usd": decimal_json(s.wasted_usd),
        "delegation_share": s.delegation_share,
        "router_overrides": s.router_overrides,
        "compactions": s.compactions,
        "compactions_failed": s.compactions_failed,
        "compaction_usd": decimal_json(s.compaction_usd),
        // The modelled range still lacks calibration from sample runs.
        "lead_only_range_usd": null,
        "prices": prices_json(prices),
    });
    let waits = &s.compaction_waits;
    if waits.completed > 0 {
        let mut breakdown = json!({
            "completed": waits.completed,
            "installed_without_wait": waits.installed_without_wait,
        });
        for (reason, joins) in waits.rows() {
            breakdown[reason] = json!({"joined": joins.joined, "waited_ms": joins.waited_ms});
        }
        stats["compaction_waits"] = breakdown;
    }
    // An unread log has the flag and no tally: there are no rows to give.
    if !s.plan_usage.is_empty() {
        let mut rows = s.plan_json();
        for model in s.plan_usage.keys() {
            rows[model]["billing"] = json!("plan");
        }
        stats["plan_models"] = rows;
    }
    if let Some(known) = s.partial_with_critic() {
        stats["total"]["known_cost_usd"] = json!(known.to_string());
    }
    for (model, tally) in &s.critic_models {
        stats["critic_models"][model] = tally.json();
        tally.include_known(&mut stats["critic_models"][model]);
        if tally.cost_usd.is_none()
            && let Some((provider, _)) = model.split_once(':')
        {
            providers[provider].include_known(&mut stats["providers"][provider]);
        }
    }
    for (model, tally) in &s.critic_plan_usage {
        stats["critic_plan_models"][model] = tally.json();
        stats["critic_plan_models"][model]["billing"] = json!("plan");
    }
    stats
}

pub(crate) fn stats_text(id: &SessionId, s: &Summary, prices: &PriceTable) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Session {id}: {} model turns, {} sidekick sessions",
        s.turns, s.children
    );
    let subtotals = s.providers();
    let model_width = s
        .models
        .keys()
        .chain(s.plan_usage.keys())
        .map(|m| m.chars().count())
        .chain(subtotals.keys().map(|p| "  subtotal ".len() + p.len()))
        .fold("model".len(), usize::max);
    let _ = write!(out, "{:<model_width$} {:>12}", "model", "input");
    let mut columns = Vec::new();
    for tier in CacheTier::ALL {
        // A plan row can be wider than the metered total, or the only user of a tier.
        let largest = s
            .plan_usage
            .values()
            .map(|t| t.usage.cache_writes.get(tier))
            .fold(s.total.usage.cache_writes.get(tier), u64::max);
        if largest == 0 {
            continue;
        }
        let heading = format!("write {}", tier.as_str());
        let width = heading.len().max(largest.to_string().len());
        let _ = write!(out, " {heading:>width$}");
        columns.push((tier, width));
    }
    let _ = writeln!(
        out,
        " {:>12} {:>12} {:>14}",
        "cache read", "output", "cost (USD)"
    );
    let row = |out: &mut String, name: &str, u: &Usage, supported: &[CacheTier], cost: &str| {
        let _ = write!(out, "{name:<model_width$} {:>12}", u.input);
        for &(tier, width) in &columns {
            let count = u.cache_writes.get(tier);
            if count == 0 && !supported.contains(&tier) {
                let _ = write!(out, " {:>width$}", "");
            } else {
                let _ = write!(out, " {count:>width$}");
            }
        }
        let _ = writeln!(out, " {:>12} {:>12} {cost:>14}", u.cache_read, u.output);
    };
    let show_known = s.partial_with_critic().is_some();
    let metered_row = |out: &mut String, name: &str, t: &Tally, tiers: &[CacheTier]| {
        let cost = match t.cost_usd {
            Some(cost) => cost.to_string(),
            None if show_known => format!("unknown{}", t.partial_note()),
            None => "unknown".to_owned(),
        };
        row(out, name, &t.usage, tiers, &cost);
    };
    // The rows are keyed `provider:model`, so each provider's rows are together; its
    // subtotal follows them.
    let mut provider_tiers = Vec::new();
    let mut models = s.models.iter().peekable();
    while let Some((model, t)) = models.next() {
        let tiers = row_family(model).tiers();
        metered_row(&mut out, model, t, tiers);
        provider_tiers.extend_from_slice(tiers);
        let provider = model.split_once(':').map_or(model.as_str(), |(p, _)| p);
        let next = models
            .peek()
            .map(|(m, _)| m.split_once(':').map_or(m.as_str(), |(p, _)| p));
        if next != Some(provider)
            && let Some(sub) = subtotals.get(provider)
        {
            metered_row(
                &mut out,
                &format!("  subtotal {provider}"),
                sub,
                &provider_tiers,
            );
            provider_tiers.clear();
        }
    }
    for (model, t) in &s.plan_usage {
        row(&mut out, model, &t.usage, &[CacheTier::Auto], "plan");
    }
    metered_row(&mut out, "total", &s.total, &CacheTier::ALL);
    let _ = writeln!(out, "Prices {}", prices_as_of(prices));
    if !s.plan_usage.is_empty() {
        let turns = s.plan_turns();
        let failed: u32 = s.plan_usage.values().map(|t| t.failed).sum();
        let _ = write!(
            out,
            "ChatGPT plan: {turns} turn{}",
            if turns == 1 { "" } else { "s" }
        );
        if failed != 0 {
            let _ = write!(
                out,
                ", {failed} failed attempt{}",
                if failed == 1 { "" } else { "s" }
            );
        }
        out.push_str(". No dollar figure. These rows are in no subtotal, not in the total, and in no spend line below.\n");
    }
    for (session, tier) in &s.unexpected_tiers {
        let _ = writeln!(
            out,
            "Session {session} logged an unexpected tier ({}).",
            tier.as_str()
        );
    }
    if s.edits.values().any(|e| e.calls > 0) {
        out.push_str("Edit failures:\n");
        for (model, e) in &s.edits {
            let _ = writeln!(
                out,
                "  {model}: {} of {} edit calls failed",
                e.failures, e.calls
            );
        }
    }
    let _ = writeln!(out, "Cold resumes: {}", s.cold_resumes.len());
    for m in &s.cold_resumes {
        let why = if m.prefix_changed {
            ", prefix changed"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  {}turn {}: gap {} s, TTL {}{why}",
            in_session(m),
            m.turn,
            m.gap_ms / 1000,
            m.tier.lifetime().map_or("not stated", |_| m.tier.as_str())
        );
    }
    let _ = writeln!(
        out,
        "Unexpected cache misses: {}",
        s.unexpected_misses.len()
    );
    for m in &s.unexpected_misses {
        if m.tier.lifetime().is_none() {
            let _ = writeln!(
                out,
                "  {}turn {}: unexpected cache miss, gap {} s, provider does not state a lifetime",
                in_session(m),
                m.turn,
                m.gap_ms / 1000,
            );
            continue;
        }
        let _ = writeln!(
            out,
            "  {}turn {}: unexpected cache miss, same prefix {} s after the last turn, inside the {} TTL",
            in_session(m),
            m.turn,
            m.gap_ms / 1000,
            m.tier.as_str()
        );
    }
    let metered = if s.has_plan() { " metered" } else { "" };
    let usd = |d: Option<Decimal>, unit: &str| match d {
        Some(d) => format!("{d}{unit}{metered}"),
        None => format!("unknown{unit}"),
    };
    let _ = writeln!(out, "Sidekick spend: {}", usd(s.sidekick_usd, ""));
    for (model, t) in &s.critic_models {
        let amount = t
            .cost_usd
            .map_or_else(|| "unknown".into(), |c| format!("${c}{metered}"));
        let _ = writeln!(out, "critic {model} {amount}{}", t.partial_note());
    }
    for line in s.critic_plan_lines() {
        let _ = writeln!(out, "{line}");
    }
    if !s.unreadable.is_empty() {
        let ids: Vec<String> = s.unreadable.iter().map(ToString::to_string).collect();
        let _ = writeln!(
            out,
            "Unreadable sessions that may be sidekick sessions: {}",
            ids.join(", ")
        );
    }
    match (s.wasted_usd, s.delegation_share) {
        (None, None) => out.push_str("Wasted spend: n/a (no delegation)\n"),
        (w, share) => {
            let _ = writeln!(out, "Wasted spend: {}", usd(w, ""));
            if let Some(share) = share {
                let _ = writeln!(out, "Plan steps delegated: {:.0}%", share * 100.0);
            }
            if let Some(n) = s.router_overrides {
                let _ = writeln!(out, "Routing overrides: {n}");
            }
        }
    }
    if s.compactions + s.compactions_failed > 0 || s.compaction_usd != Some(Decimal::ZERO) {
        let _ = writeln!(
            out,
            "Compactions: {}, {} failed, cost {}",
            s.compactions,
            s.compactions_failed,
            usd(s.compaction_usd, " USD")
        );
    }
    let waits = &s.compaction_waits;
    if waits.completed > 0 {
        let _ = writeln!(
            out,
            "Background compactions: {} completed, {} installed without waiting",
            waits.completed, waits.installed_without_wait
        );
        for (reason, joins) in waits.rows() {
            let _ = writeln!(
                out,
                "  {reason}: {} joined, {} ms",
                joins.joined, joins.waited_ms
            );
        }
    }
    out
}

/// `session <id> ` for a miss in a sidekick session's log.
fn in_session(m: &Miss) -> String {
    m.session
        .map(|s| format!("session {s} "))
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use fusor_protocol::journal::{BranchState, LandMode};
    use fusor_protocol::task::GitSha;
    use fusor_protocol::{CacheIntent, Effort, ModelRef, ProviderId, SessionMeta};

    use super::*;

    #[tokio::test]
    async fn a_turn_after_a_cross_provider_switch_is_keyed_at_the_new_provider() {
        cross_provider_rows(None).await;
    }

    #[tokio::test]
    async fn a_billed_refusal_that_was_undone_is_keyed_at_the_new_provider() {
        let refused = Usage {
            input: 71,
            output: 8,
            ..Usage::default()
        };
        cross_provider_rows(Some(refused)).await;
    }

    /// One turn at Anthropic and one after a change to OpenAI. With `refused`, OpenAI
    /// refuses that request, billed for `refused`, and it is sent again at Anthropic.
    async fn cross_provider_rows(refused: Option<Usage>) {
        use std::sync::Arc;

        use fusor_agent::{
            CreatedSession, DenyAll, FakeProvider, LeadConfig, ScriptedTurn, Session, SessionDeps,
            SpendMeter, SwitchRequest, TurnOutcome,
        };
        use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
        use fusor_protocol::{ContentBlock, ErrorClass, Message, Role, StopReason};
        use fusor_provider::ProviderError;
        use fusor_provider::retry::FakeClock;
        use fusor_tools::{ProcessGroups, ToolRegistry};
        use tokio_util::sync::CancellationToken;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let store = Arc::new(SessionStore::open(&root.join("fusor")).unwrap());
        let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        let opus = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        };
        let luna = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        };
        let cfg = LeadConfig {
            model: opus.clone(),
            effort: Effort::Medium,
            max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
            cache_intent: CacheIntent::Long,
            max_turns: None,
            budget_usd: None,
            retry: Default::default(),
            cap_chars: 30_000,
            final_tool: None,
            role: AgentRole::Lead,
            delegation: false,
            compact_at: None,
            compact_background: true,
        };
        let reply = |usage| {
            Ok(ScriptedTurn {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: "done".into(),
                        extra: Default::default(),
                    }],
                },
                usage,
                stop: StopReason::EndTurn,
            })
        };
        let first = Usage {
            input: 500,
            output: 21,
            ..Usage::default()
        };
        let second = Usage {
            input: 900,
            output: 37,
            ..Usage::default()
        };
        let old = Arc::new(FakeProvider::new(vec![reply(first), reply(second)]));
        let answer = match refused {
            Some(usage) => Err(ProviderError {
                class: ErrorClass::Invalid,
                status: Some(400),
                message: "refused".into(),
                usage: Some(usage),
            }),
            None => reply(second),
        };
        let new = Arc::new(FakeProvider::new(vec![answer]).with_id(ProviderId::OpenAi));
        let deps = |session| SessionDeps {
            provider: old.clone(),
            tools: ToolRegistry::m0_default(),
            policy: Policy::new(
                PermissionMode::Default,
                true,
                &root,
                &root.join("home"),
                &root.join("fusor"),
            ),
            store: store.clone(),
            prices: prices.clone(),
            instructions: vec![],
            on_demand: None,
            groups: Arc::new(ProcessGroups::new()),
            clock: Arc::new(FakeClock::new()),
            cwd: root.clone(),
            project_root: root.clone(),
            session,
            approver: Arc::new(DenyAll),
            overlay: Arc::new(PolicyOverlay::new()),
            inbox: None,
            meter: Arc::new(SpendMeter::new(None, None)),
            task: None,
            parent_env: None,
            timeout_cap: None,
            system: None,
            stored: None,
            nonces: None,
            on_demand_fs: None,
            task_mark: None,
            scanner: None,
            live: None,
            compactor: None,
            interrupt: None,
        };
        let done = TurnOutcome::Completed {
            text: "done".into(),
        };
        let id = {
            let mut s = Session::new(deps(None), cfg.clone()).unwrap();
            assert_eq!(s.run("one".into(), CancellationToken::new()).await, done);
            *s.id()
        };
        let reopened = CreatedSession::reopen(&store, &id).unwrap();
        let mut s = Session::resume(deps(Some(reopened)), cfg.clone()).unwrap();
        s.model_switch()
            .request(SwitchRequest {
                provider: Some(new.clone()),
                confirmed: true,
                ..SwitchRequest::new(luna.clone(), CacheIntent::Short, None)
            })
            .unwrap();
        assert_eq!(s.run("two".into(), CancellationToken::new()).await, done);

        let spend = s.spend_usd();
        drop(s);

        let summary = Summary::from_session(&store, &id, &prices).unwrap();
        let mut anthropic = Tally::default();
        let mut openai = Tally::default();
        let cost = |m, u| Some(turn_cost(prices.require_ref(m).unwrap(), u));
        anthropic.add(&first, cost(&opus, &first));
        // The refused request is billed at the provider that refused it, and the same
        // request answered at the old one is billed there.
        let at_new = refused.unwrap_or(second);
        openai.add(&at_new, cost(&luna, &at_new));
        if refused.is_some() {
            anthropic.add(&second, cost(&opus, &second));
        }
        let total = anthropic.cost_usd.unwrap() + openai.cost_usd.unwrap();
        assert_eq!(
            summary.models,
            BTreeMap::from([
                ("anthropic:claude-opus-5-5".into(), anthropic.clone()),
                ("openai:gpt-6-luna".into(), openai.clone()),
            ])
        );
        assert!(!summary.models.contains_key("anthropic:gpt-6-luna"));
        assert_eq!(
            summary.providers(),
            BTreeMap::from([("anthropic".into(), anthropic), ("openai".into(), openai),])
        );
        assert_eq!(summary.total.cost_usd, Some(total));
        assert_eq!(spend, total);
        let log = store.read_log(&id).unwrap();
        assert_eq!(
            fusor_agent::billed_costs(&log, &prices).sum::<Option<Decimal>>(),
            Some(total)
        );
        let reopened = CreatedSession::reopen(&store, &id).unwrap();
        let last = fusor_tui::resume::last_lead(&log).unwrap().clone();
        assert_eq!(
            last,
            if refused.is_some() {
                opus
            } else {
                luna.clone()
            }
        );
        let resumed = Session::resume(deps(Some(reopened)), LeadConfig { model: last, ..cfg });
        assert_eq!(resumed.unwrap().spend_usd(), total);
        assert_eq!(old.requests().len(), 1 + usize::from(refused.is_some()));
        assert_eq!(new.requests().len(), 1);
        assert_eq!(new.requests()[0].model, luna.model);
    }

    #[test]
    fn a_turn_after_a_lead_model_switch_is_keyed_at_its_provider() {
        use fusor_protocol::{BlobRef, Message, RequestMeta, Role, StopReason};

        let id = "019f1249-592a-7522-8f05-01ca8dd70bf6".parse().unwrap();
        let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        let ts = Timestamp::now();
        let record = |seq, event| LogRecord {
            seq,
            ts,
            schema: 1,
            event,
        };
        let meta = SessionMeta {
            created_at: ts,
            cwd: "/repo".into(),
            project_root: "/repo".into(),
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-opus-5-5".into(),
            },
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: CacheTier::H1,
            unattended: false,
            fusor_version: "0.0.1".into(),
            parent: None,
            role: AgentRole::Lead,
            approve_exec_config: false,
        };
        let to = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        };
        for (role, key) in [
            (AgentRole::Lead, "openai:gpt-6-luna"),
            (AgentRole::Sidekick, "anthropic:gpt-6-luna"),
        ] {
            let log = [
                record(1, LogEvent::SessionStarted { meta: meta.clone() }),
                record(
                    2,
                    LogEvent::ModelSwitch {
                        role,
                        from: Some(meta.model.clone()),
                        to: to.clone(),
                        fusion: None,
                        profile: None,
                        prompt_tokens: 100,
                        estimate_usd: None,
                        confirmed: false,
                    },
                ),
                record(
                    3,
                    LogEvent::ModelTurn {
                        draft: None,
                        model: to.model.clone(),
                        request: RequestMeta {
                            effort: Effort::Medium,
                            cache_intent: CacheIntent::Long,
                            cache_tier: CacheTier::H12,
                            max_tokens: Some(1000),
                            prefix: BlobRef {
                                sha256: "00ff".into(),
                                len: 42,
                            },
                            message_count: 1,
                        },
                        message: Message {
                            role: Role::Assistant,
                            content: Vec::new(),
                        },
                        usage: Usage {
                            input: 100,
                            ..Usage::default()
                        },
                        cost_usd: Decimal::ZERO,
                        stop: StopReason::EndTurn,
                        duration_ms: 10,
                        billing: None,
                        compaction: None,
                    },
                ),
            ];
            let summary = Summary::from_log(&id, &log, &prices, None).unwrap();
            assert_eq!(summary.models.keys().collect::<Vec<_>>(), [key]);
        }
    }

    const LUNA: &str = "gpt-6-luna";

    fn test_prices() -> PriceTable {
        load_price_table(
            r#"{"as_of":"2099-01-01","source":"test","models":{
                "openai:gpt-6-luna":{"source":"test","base":{
                    "input":"1","output":"5","cache_read":"0.1",
                    "cache_write":{"30m":"1.25","12h":"2.5"}
                }}
            }}"#,
            None,
        )
        .unwrap()
    }

    fn start(
        store: &SessionStore,
        parent: Option<(&fusor_store::LiveLock, TaskId)>,
    ) -> fusor_store::LiveLock {
        let meta = SessionMeta {
            created_at: Timestamp::now(),
            cwd: "/repo".into(),
            project_root: "/repo".into(),
            model: ModelRef {
                provider: ProviderId::OpenAi,
                model: LUNA.into(),
            },
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: CacheTier::H12,
            unattended: true,
            fusor_version: "test".into(),
            parent: parent.map(|(lead, task)| fusor_protocol::ParentRef {
                session: lead.id().to_string(),
                task,
                attempt: 1,
            }),
            role: if parent.is_some() {
                AgentRole::Sidekick
            } else {
                AgentRole::Lead
            },
            approve_exec_config: false,
        };
        let (_, lock) = match parent {
            Some((lead, _)) => store.create_child_session(lead, &meta),
            None => store.create_session(&meta),
        }
        .unwrap();
        store
            .append(&lock, &LogEvent::SessionStarted { meta })
            .unwrap();
        lock
    }

    fn turn(cost: &str, usage: Usage) -> LogEvent {
        use fusor_protocol::{BlobRef, Message, RequestMeta, Role, StopReason};

        LogEvent::ModelTurn {
            draft: None,
            model: LUNA.into(),
            request: RequestMeta {
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                cache_tier: CacheTier::H12,
                max_tokens: Some(4096),
                prefix: BlobRef {
                    sha256: "a".repeat(64),
                    len: 42,
                },
                message_count: 1,
            },
            message: Message {
                role: Role::Assistant,
                content: vec![],
            },
            usage,
            cost_usd: cost.parse().unwrap(),
            stop: StopReason::EndTurn,
            duration_ms: 5,
            billing: None,
            compaction: None,
        }
    }

    fn failed_attempt(usage: Usage) -> LogEvent {
        LogEvent::ProviderError {
            class: fusor_protocol::ErrorClass::Overloaded,
            attempt: 1,
            model: Some(ModelRef {
                provider: ProviderId::OpenAi,
                model: LUNA.into(),
            }),
            usage: Some(usage),
            message: None,
            billing: None,
            compaction: None,
        }
    }

    fn print_result(id: &SessionId, summary: &Summary, prices: &PriceTable) -> Value {
        crate::output::result_json(
            crate::headless::OutputFormat::Json,
            &fusor_agent::TurnOutcome::Completed {
                text: "done".into(),
            },
            id,
            42,
            summary,
            prices,
            &crate::output::RunInfo {
                fallback: None,
                delegation: "on",
                profile: "test",
                approve_exec_config: false,
                report: None,
                plan_stop: None,
                openai_key: false,
                own_sidekick: false,
                unfinished: &[],
                landings: &[],
                pending: &[],
            },
        )
    }

    #[test]
    fn chat_cost_keeps_scout_and_plan_use_separate_on_a_shared_model() {
        use fusor_tui::{Charge, CostRole, ModelCost};
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let mut private = claim(2, 2);
        if let JournalEntry::TaskClaimed { envelope, .. } = &mut private {
            envelope.base_sha = Some(GitSha::parse(&"a".repeat(40)).unwrap());
        }
        store.journal_append(&lead, &private).unwrap();
        let scout = start(&store, Some((&lead, TaskId(1))));
        let child = start(&store, Some((&lead, TaskId(2))));
        let retry = start(&store, Some((&lead, TaskId(2))));
        for (lock, amount) in [
            (&lead, "0.005"),
            (&scout, "0.005"),
            (&child, "0.001"),
            (&retry, "0.0005"),
        ] {
            store.append(lock, &turn(amount, tokens(2))).unwrap();
        }
        store.append(&scout, &plan_turn(2)).unwrap();
        store.append(&lead, &plan_turn(2)).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        let known = |amount| Charge::Known(Decimal::new(amount, 4));
        assert_eq!(report.total, known(115));
        assert_eq!(report.rows.len(), 3);
        for (role, amount, plan) in [
            (CostRole::Lead, 50, true),
            (CostRole::Sidekick, 15, false),
            (CostRole::Scout, 50, true),
        ] {
            assert_eq!(
                report.rows[&(role, KEY.into())],
                ModelCost {
                    metered: Some(known(amount)),
                    plan
                }
            );
        }
        let summary = Summary::from_session(&store, lead.id(), &prices).unwrap();
        assert_eq!(
            summary.sidekick_models[KEY].cost_usd,
            Some(Decimal::new(65, 4))
        );
        assert_eq!(summary.plan_turns(), 2);

        store.append(&retry, &failed_attempt(tokens(1))).unwrap();
        let mut unpriced = prices;
        unpriced.models.clear();
        let partial = session_cost(&store, lead.id(), &unpriced).unwrap();
        assert_eq!(partial.total, Charge::Unknown(Some(Decimal::new(115, 4))));
        assert_eq!(
            partial.rows[&(CostRole::Sidekick, KEY.into())].metered,
            Some(Charge::Unknown(Some(Decimal::new(15, 4))))
        );
        assert!(partial.issue.unwrap().contains("no model price"));
    }

    #[test]
    fn wasted_spend_keeps_only_the_latest_restart_of_each_task_and_attempt() {
        let (_, summary) = session_with(|store, lead| {
            store.journal_append(lead, &init(lead)).unwrap();
            for (task, amount) in [
                (1, "0.01"),
                (2, "0.02"),
                (1, "0.04"),
                (1, "0.08"),
                (2, "0.16"),
            ] {
                let child = start(store, Some((lead, TaskId(task))));
                store.append(&child, &turn(amount, tokens(1))).unwrap();
            }
        });
        assert_eq!(summary.wasted_usd, Some(Decimal::new(7, 2)));
    }

    #[test]
    fn chat_cost_keeps_readable_receipts_when_the_journal_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        std::fs::write(
            store.log_path(lead.id()).with_file_name("journal.jsonl"),
            "{}\n",
        )
        .unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        let amount = Decimal::new(25, 2);
        assert_eq!(report.total, Charge::Unknown(Some(amount)));
        assert_eq!(
            report.rows[&(CostRole::Lead, KEY.into())].metered,
            Some(Charge::Known(amount))
        );
        assert!(report.issue.unwrap().contains("journal"));
        assert_eq!(
            Summary::from_session(&store, lead.id(), &prices)
                .unwrap()
                .total
                .cost_usd,
            Some(amount)
        );
    }

    #[test]
    fn chat_cost_notices_a_lost_lead_log_after_resume() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        let id = *lead.id();
        drop(lead);
        std::fs::remove_file(store.log_path(&id)).unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lead = store.lock_session(&id).unwrap().unwrap();
        assert!(Summary::for_reopen(&store, &id, &prices).unwrap().1);
        store
            .append(
                &lead,
                &LogEvent::SessionResumed {
                    model: store.meta(&id).unwrap().model,
                    fusor_version: "test".into(),
                },
            )
            .unwrap();
        for cents in [0, 4] {
            let report = session_cost(&store, &id, &prices).unwrap();
            assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(cents, 2))));
            assert!(report.issue.unwrap().contains("lead log"));
            assert!(Summary::for_reopen(&store, &id, &prices).unwrap().1);
            store.append(&lead, &turn("0.04", tokens(1))).unwrap();
        }
    }

    #[test]
    fn chat_cost_marks_the_lead_model_partial_after_losing_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        let id = *lead.id();
        drop(lead);
        std::fs::remove_file(store.log_path(&id)).unwrap();
        assert!(session_cost(&store, &id, &prices).unwrap().lead_log_missing);

        let store = SessionStore::open(dir.path()).unwrap();
        let lead = store.lock_session(&id).unwrap().unwrap();
        store
            .append(
                &lead,
                &LogEvent::SessionResumed {
                    model: store.meta(&id).unwrap().model,
                    fusor_version: "test".into(),
                },
            )
            .unwrap();
        store.append(&lead, &turn("0.04", tokens(1))).unwrap();
        let report = session_cost(&store, &id, &prices).unwrap();
        assert_eq!(
            report.rows[&(CostRole::Lead, KEY.into())].metered,
            Some(Charge::Unknown(Some(Decimal::new(4, 2))))
        );
    }

    #[test]
    fn chat_cost_ignores_a_scout_started_after_the_cutoff_on_a_shared_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let first = start(&store, Some((&lead, TaskId(1))));
        store.append(&first, &turn("0.04", tokens(1))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 4)).unwrap();
        store.journal_append(&lead, &claim(2, 1)).unwrap();
        let second = start(&store, Some((&lead, TaskId(2))));
        let at = store.meta(second.id()).unwrap().created_at;
        assert!(store.read_log(second.id()).unwrap()[0].ts > at);
        store.append(&second, &turn("0.10", tokens(1))).unwrap();

        let report = session_cost_at(&store, lead.id(), &prices, at).unwrap();
        let known = Charge::Known(Decimal::new(4, 2));
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())].metered,
            Some(known)
        );
        assert_eq!(report.total, known);
        assert!(report.issue.is_none());
    }

    #[test]
    fn chat_cost_keeps_a_shared_scout_model_partial_when_one_log_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let first = start(&store, Some((&lead, TaskId(1))));
        store.append(&first, &turn("0.10", tokens(1))).unwrap();
        store.journal_append(&lead, &claim(2, 1)).unwrap();
        let second = start(&store, Some((&lead, TaskId(2))));
        store.append(&second, &turn("0.04", tokens(1))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 14)).unwrap();
        std::fs::remove_file(store.log_path(first.id())).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(14, 2))));
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())].metered,
            Some(Charge::Unknown(Some(Decimal::new(4, 2))))
        );
        assert_eq!(
            report.rows[&(CostRole::Unattributed, String::new())].metered,
            Some(Charge::Known(Decimal::new(10, 2)))
        );
    }

    fn claim(task_id: u32, step: u32) -> JournalEntry {
        let mut claim = crate::launch::tests::scout_claim();
        if let JournalEntry::TaskClaimed { task, envelope, .. } = &mut claim {
            *task = TaskId(task_id);
            envelope.task_id = *task;
            envelope.plan_ref.step = StepId(step);
        }
        claim
    }

    fn checkpoint(step: u32, cents: i64) -> JournalEntry {
        JournalEntry::StepSpend {
            step: StepId(step),
            usd: Decimal::new(cents, 2),
        }
    }

    #[test]
    fn chat_cost_keeps_checkpoint_gaps_off_a_later_models_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let first = start(&store, Some((&lead, TaskId(1))));
        store.append(&first, &turn("0.10", tokens(1))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 10)).unwrap();
        std::fs::remove_file(store.log_path(first.id())).unwrap();
        store.journal_append(&lead, &claim(2, 1)).unwrap();
        let retry = start(&store, Some((&lead, TaskId(2))));
        let mut later = turn("0.04", tokens(1));
        if let LogEvent::ModelTurn { model, .. } = &mut later {
            *model = "later".into();
        }
        store.append(&retry, &later).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(10, 2))));
        assert!(report.issue.unwrap().contains("log"));
        for (role, model, cents) in [
            (CostRole::Scout, "openai:later", 4),
            (CostRole::Unattributed, "", 6),
        ] {
            assert_eq!(
                report.rows[&(role, model.into())].metered,
                Some(Charge::Known(Decimal::new(cents, 2)))
            );
        }
        // Only the newer session's metadata survives. It cannot identify a payer.
        std::fs::remove_dir_all(store.log_path(first.id()).parent().unwrap()).unwrap();
        std::fs::remove_file(store.log_path(retry.id())).unwrap();
        store.journal_append(&lead, &checkpoint(1, 10)).unwrap();
        store.journal_append(&lead, &checkpoint(2, 5)).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(15, 2))));
        assert_eq!(report.rows.len(), 2);
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())].metered,
            Some(Charge::Unknown(None))
        );
        assert_eq!(
            report.rows[&(CostRole::Unattributed, String::new())].metered,
            Some(Charge::Known(Decimal::new(15, 2)))
        );
    }

    #[test]
    fn chat_cost_reads_lead_children_and_journal_as_of_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        store.append(&child, &turn("0.04", tokens(1))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 4)).unwrap();
        let at = store.read_journal(lead.id()).unwrap().last().unwrap().ts;
        store
            .append(
                &lead,
                &LogEvent::SessionResumed {
                    model: ModelRef {
                        provider: ProviderId::Anthropic,
                        model: "later".into(),
                    },
                    fusor_version: "test".into(),
                },
            )
            .unwrap();
        store.append(&lead, &turn("0.11", tokens(1))).unwrap();
        store.append(&child, &turn("0.02", tokens(1))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 6)).unwrap();
        let later = start(&store, Some((&lead, TaskId(2))));
        store.append(&later, &plan_turn(1)).unwrap();
        let report = session_cost_at(&store, lead.id(), &prices, at).unwrap();
        assert_eq!(report.total, Charge::Known(Decimal::new(29, 2)));
        assert!(report.issue.is_none());
        assert_eq!(report.rows.len(), 2);
        for (role, cents) in [(CostRole::Lead, 25), (CostRole::Scout, 4)] {
            assert_eq!(
                report.rows[&(role, KEY.into())].metered,
                Some(Charge::Known(Decimal::new(cents, 2)))
            );
        }
        assert_eq!(
            Summary::from_session(&store, lead.id(), &prices)
                .unwrap()
                .total
                .cost_usd,
            Some(Decimal::new(42, 2))
        );
    }

    #[test]
    fn chat_cost_detects_a_lost_plan_only_session_on_a_shared_step() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        store.append(&child, &plan_turn(1)).unwrap();
        store.journal_append(&lead, &checkpoint(1, 0)).unwrap();
        store.journal_append(&lead, &JournalEntry::TaskResult {
            task: TaskId(1),
            result: serde_json::from_value(json!({
                "task_id":"t1","plan_ref":{"step":"s1","version":1},"status":"done",
                "review":{"diffstat":[],"hunks":[],"omitted":[],"full":true,"sampled":false,"logs":{}},
                "checks":{},"flags":[],
                "report":{"claimed_status":"done","findings":[],"open_questions":[],"notes":"done"}
            })).unwrap(),
        }).unwrap();
        store.journal_append(&lead, &claim(2, 1)).unwrap();
        // A queued claim alone need not have a session yet.
        let amount = Decimal::new(25, 2);
        assert_eq!(
            session_cost(&store, lead.id(), &prices).unwrap().total,
            Charge::Known(amount)
        );
        // A report already in citation checking came from a running session.
        let checking = moved(TaskId(2), TaskState::Running, TaskState::CitationCheck);
        store.journal_append(&lead, &checking).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(amount)));
        assert!(report.issue.unwrap().contains("session"));
        let other = start(&store, Some((&lead, TaskId(2))));
        store.append(&other, &plan_turn(1)).unwrap();
        std::fs::remove_dir_all(store.log_path(child.id()).parent().unwrap()).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(amount)));
        assert!(report.issue.unwrap().contains("session"));
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())],
            ModelCost {
                metered: None,
                plan: true
            }
        );
        let (summary, partial) = Summary::for_reopen(&store, lead.id(), &prices).unwrap();
        assert!(partial);
        assert_eq!(summary.total.cost_usd, Some(amount));
    }

    #[test]
    fn chat_cost_keeps_readable_turns_within_a_damaged_log() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        for lock in [&lead, &child] {
            store.append(lock, &turn("0.10", tokens(1))).unwrap();
            store
                .append(
                    lock,
                    &LogEvent::CompactionClosed {
                        id: 99,
                        disposition: CompactionDisposition::Cancelled,
                        join_reason: None,
                        waited_ms: None,
                    },
                )
                .unwrap();
            store.append(lock, &turn("0.04", tokens(1))).unwrap();
        }
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(28, 2))));
        assert!(report.issue.unwrap().contains("unreadable"));
        for role in [CostRole::Lead, CostRole::Scout] {
            assert_eq!(
                report.rows[&(role, KEY.into())].metered,
                Some(Charge::Known(Decimal::new(14, 2)))
            );
        }
        assert!(Summary::from_session(&store, lead.id(), &prices).is_err());
        assert!(Summary::for_reopen(&store, lead.id(), &prices).is_err());
    }

    #[test]
    fn chat_cost_keeps_other_logs_and_checkpoints_when_one_log_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        store
            .append(
                &child,
                &LogEvent::CompactionClosed {
                    id: 99,
                    disposition: CompactionDisposition::Cancelled,
                    join_reason: None,
                    waited_ms: None,
                },
            )
            .unwrap();
        let retry = start(&store, Some((&lead, TaskId(1))));
        store.append(&retry, &turn("0.04", tokens(1))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 14)).unwrap();
        // The same error must still stop resume and headless stats.
        assert!(Summary::for_reopen(&store, lead.id(), &prices).is_err());
        assert!(Summary::from_session(&store, lead.id(), &prices).is_err());
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(39, 2))));
        let why = report.issue.unwrap();
        assert!(
            why.contains("unreadable") && why.contains("checkpoint"),
            "{why}"
        );
        for (role, model, cents) in [
            (CostRole::Lead, KEY, 25),
            (CostRole::Scout, KEY, 4),
            (CostRole::Unattributed, "", 10),
        ] {
            assert_eq!(
                report.rows[&(role, model.into())].metered,
                Some(Charge::Known(Decimal::new(cents, 2)))
            );
        }
        std::fs::write(store.log_path(lead.id()), "{}\n").unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(14, 2))));
        assert!(report.issue.unwrap().contains("lead log"));
    }

    #[test]
    fn chat_cost_checks_a_zero_checkpoint_and_the_leads_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        store.journal_append(&lead, &checkpoint(1, 0)).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::ZERO)));
        assert!(report.issue.unwrap().contains("session"));
        let child = start(&store, Some((&lead, TaskId(1))));
        store.append(&child, &plan_turn(1)).unwrap();
        assert_eq!(
            session_cost(&store, lead.id(), &prices).unwrap().total,
            Charge::Known(Decimal::ZERO)
        );
        std::fs::remove_file(store.log_path(lead.id()).with_file_name("meta.json")).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::ZERO)));
        assert!(report.issue.unwrap().contains("metadata"));
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())],
            ModelCost {
                metered: None,
                plan: true
            }
        );
    }

    #[test]
    fn chat_cost_recovers_a_child_from_its_log_without_changing_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        store.append(&child, &turn("0.04", tokens(1))).unwrap();
        let meta = store.log_path(child.id()).with_file_name("meta.json");
        for missing in [false, true] {
            if missing {
                std::fs::remove_file(&meta).unwrap();
            } else {
                std::fs::write(&meta, "{").unwrap();
            }
            let report = session_cost(&store, lead.id(), &prices).unwrap();
            let amount = Decimal::new(4, 2);
            assert_eq!(report.total, Charge::Unknown(Some(amount)));
            assert!(report.issue.unwrap().contains("metadata"));
            assert_eq!(
                report.rows[&(CostRole::Scout, KEY.into())].metered,
                Some(Charge::Known(amount))
            );
            let (summary, partial) = Summary::for_reopen(&store, lead.id(), &prices).unwrap();
            assert!(partial);
            assert_eq!(summary.known_usd, Decimal::ZERO);
            assert_eq!(summary.total.cost_usd, missing.then_some(Decimal::ZERO));
            assert_eq!(
                Summary::from_session(&store, lead.id(), &prices)
                    .unwrap()
                    .total,
                summary.total
            );
        }
    }

    #[test]
    fn chat_cost_notices_a_missing_journal_only_when_expected() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        assert_eq!(
            session_cost(&store, lead.id(), &prices).unwrap().total,
            Charge::Known(Decimal::ZERO)
        );
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let scout = start(&store, Some((&lead, TaskId(1))));
        store.append(&scout, &turn("0.04", tokens(1))).unwrap();
        std::fs::remove_file(store.log_path(lead.id()).with_file_name("journal.jsonl")).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        let amount = Decimal::new(4, 2);
        assert_eq!(report.total, Charge::Unknown(Some(amount)));
        assert!(report.issue.unwrap().contains("journal"));
        assert_eq!(
            report.rows[&(CostRole::Sidekick, KEY.into())].metered,
            Some(Charge::Known(amount))
        );
        // Resume can recreate a journal without restoring any claims.
        let store = SessionStore::open(dir.path()).unwrap();
        store
            .journal_append(&lead, &JournalEntry::FolderFiles { loaded: false })
            .unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(amount)));
        assert!(report.issue.unwrap().contains("journal"));
        store.journal_append(&lead, &claim(2, 2)).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(amount)));
        assert!(report.issue.unwrap().contains("journal"));
    }

    #[test]
    fn chat_cost_keeps_a_missing_childs_checkpoint_without_changing_stats() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.25", tokens(1))).unwrap();
        store.journal_append(&lead, &claim(1, 1)).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        store.append(&child, &turn("0.10", tokens(2))).unwrap();
        store.journal_append(&lead, &checkpoint(1, 10)).unwrap();
        std::fs::remove_file(store.log_path(child.id())).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(35, 2))));
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())].metered,
            Some(Charge::Unknown(None))
        );
        assert_eq!(
            report.rows[&(CostRole::Unattributed, String::new())].metered,
            Some(Charge::Known(Decimal::new(10, 2)))
        );
        let issue = report.issue.unwrap();
        assert!(
            issue.contains("log") && issue.contains("checkpoint"),
            "{issue}"
        );
        assert_eq!(
            Summary::from_session(&store, lead.id(), &prices)
                .unwrap()
                .total
                .cost_usd,
            Some(Decimal::new(25, 2))
        );
        let (reopened, partial) = Summary::for_reopen(&store, lead.id(), &prices).unwrap();
        assert!(partial);
        assert_eq!(reopened.total.cost_usd, Some(Decimal::new(25, 2)));
        assert_eq!(reopened.known_usd, Decimal::new(25, 2));

        // The same checkpoint also covers an unpriced attempt on another
        // model. Neither model can claim all ten cents.
        let retry = start(&store, Some((&lead, TaskId(1))));
        let mut attempt = failed_attempt(tokens(2));
        if let LogEvent::ProviderError { model: Some(m), .. } = &mut attempt {
            m.model = "unpriced".into();
        }
        store.append(&retry, &attempt).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(35, 2))));
        for key in [KEY, "openai:unpriced"] {
            assert_eq!(
                report.rows[&(CostRole::Scout, key.into())].metered,
                Some(Charge::Unknown(None))
            );
        }
        assert_eq!(
            report.rows[&(CostRole::Unattributed, String::new())].metered,
            Some(Charge::Known(Decimal::new(10, 2)))
        );
    }

    #[test]
    fn chat_cost_reports_a_missing_log_even_without_a_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        let child = start(&store, Some((&lead, TaskId(1))));
        std::fs::remove_file(store.log_path(child.id())).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::ZERO)));
        assert_eq!(
            report.rows[&(CostRole::Sidekick, KEY.into())].metered,
            Some(Charge::Unknown(None))
        );
        assert!(report.issue.unwrap().contains("log"));
        std::fs::remove_file(store.log_path(lead.id())).unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::ZERO)));
        let why = report.issue.unwrap();
        assert!(
            why.contains("lead log") && why.contains("sidekick log"),
            "{why}"
        );
    }

    #[test]
    fn chat_cost_compares_cumulative_step_spend_before_grouping_scouts_by_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        let checkpoint = |cents| store.journal_append(&lead, &checkpoint(1, cents)).unwrap();
        for (n, amount) in [(1, "0.01"), (2, "0.02")] {
            store.journal_append(&lead, &claim(n, 1)).unwrap();
            let scout = start(&store, Some((&lead, TaskId(n))));
            store.append(&scout, &turn(amount, tokens(1))).unwrap();
            checkpoint(i64::from(n * 2 - 1));
        }
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Known(Decimal::new(3, 2)));
        assert_eq!(report.rows.len(), 1);
        assert_eq!(
            report.rows[&(CostRole::Scout, KEY.into())].metered,
            Some(report.total)
        );
        assert!(report.issue.is_none());
        let retry = start(&store, Some((&lead, TaskId(2))));
        store.append(&retry, &turn("0.04", tokens(1))).unwrap();
        for cents in [7, 8] {
            let report = session_cost(&store, lead.id(), &prices).unwrap();
            assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(cents, 2))));
            assert!(report.issue.unwrap().contains("checkpoint"));
            checkpoint(8);
        }
    }

    #[test]
    fn chat_cost_does_not_double_count_a_checkpoint_without_its_claim() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        let child = start(&store, Some((&lead, TaskId(1))));
        store.append(&child, &turn("0.10", tokens(1))).unwrap();
        for (cents, known) in [(9, 10), (10, 10), (12, 12)] {
            store.journal_append(&lead, &checkpoint(1, cents)).unwrap();
            let report = session_cost(&store, lead.id(), &prices).unwrap();
            assert_eq!(report.total, Charge::Unknown(Some(Decimal::new(known, 2))));
            assert!(report.issue.unwrap().contains("checkpoint"));
            assert_eq!(report.rows.len(), if cents > 10 { 2 } else { 1 });
            if cents > 10 {
                assert_eq!(
                    report.rows[&(CostRole::Unattributed, String::new())].metered,
                    Some(Charge::Known(Decimal::new(2, 2)))
                );
            }
        }
    }

    #[test]
    fn chat_cost_reports_an_unreadable_log_once_and_keeps_the_resume_diagnosis() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let prices = test_prices();
        let lead = start(&store, None);
        let child = start(&store, Some((&lead, TaskId(1))));
        std::fs::write(store.log_path(child.id()), "{}\n").unwrap();
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        let issue = report.issue.unwrap();
        assert_eq!(issue.matches("unreadable").count(), 1, "{issue}");
        let (reopened, partial) = Summary::for_reopen(&store, lead.id(), &prices).unwrap();
        assert!(partial);
        assert_eq!(
            reopened.cost_issue,
            Summary::from_session(&store, lead.id(), &prices)
                .unwrap()
                .cost_issue
        );
    }

    #[test]
    fn chat_cost_identifies_missing_child_records_even_after_an_unpriced_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lead = start(&store, None);
        store.append(&lead, &turn("0.01", tokens(1))).unwrap();
        store.append(&lead, &failed_attempt(tokens(1))).unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        let corrupt = |id: &SessionId| {
            // Valid JSON marks a committed record. A torn tail is ignored.
            std::fs::write(store.log_path(id), "{}\n").unwrap();
            assert!(store.read_log(id).is_err());
        };
        corrupt(child.id());
        let mut prices = test_prices();
        prices.models.clear();
        let cost = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(cost.total, Charge::Unknown(Some(Decimal::new(1, 2))));
        let issue = cost.issue.unwrap();
        assert!(
            issue.contains("no model price") && issue.contains("unreadable"),
            "{issue}"
        );
        let (reopened, partial) = Summary::for_reopen(&store, lead.id(), &prices).unwrap();
        assert!(partial);
        assert_eq!(
            reopened.cost_issue,
            Summary::from_session(&store, lead.id(), &prices)
                .unwrap()
                .cost_issue
        );
        corrupt(lead.id());
        let report = session_cost(&store, lead.id(), &prices).unwrap();
        assert_eq!(report.total, Charge::Unknown(Some(Decimal::ZERO)));
        let why = report.issue.unwrap();
        assert!(
            why.contains("lead log") && why.contains("sidekick"),
            "{why}"
        );
    }

    #[test]
    fn a_key_session_prints_what_it_printed_before() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lead = start(&store, None);
        let mut usage = Usage {
            input: 100,
            cache_read: 20,
            output: 15,
            ..Usage::default()
        };
        usage.cache_writes.add(CacheTier::H12, 30);
        store.append(&lead, &turn("0.25", usage)).unwrap();
        store
            .append(
                &lead,
                &failed_attempt(Usage {
                    input: 10_000,
                    ..Usage::default()
                }),
            )
            .unwrap();
        let child = start(&store, Some((&lead, TaskId(1))));
        store
            .append(
                &child,
                &turn(
                    "0.10",
                    Usage {
                        input: 50,
                        output: 10,
                        ..Usage::default()
                    },
                ),
            )
            .unwrap();

        let prices = test_prices();
        let id = lead.id();
        let s = Summary::from_session(&store, id, &prices).unwrap();
        let normalized = |text: String| {
            text.replace(&id.to_string(), "LEAD")
                .replace(&child.id().to_string(), "CHILD")
        };
        assert_eq!(
            normalized(stats_text(id, &s, &prices)),
            include_str!("testdata/key_session_stats.txt")
        );
        assert_eq!(
            normalized(format!("{:#}", stats_json(id, &s, &prices))),
            include_str!("testdata/key_session_stats_json.txt")
        );
        assert_eq!(
            normalized(crate::output::cost_line(&s, &prices)),
            include_str!("testdata/key_session_cost.txt")
        );
        assert_eq!(
            normalized(print_result(id, &s, &prices).to_string()),
            include_str!("testdata/key_session_result.txt")
        );
    }

    use fusor_agent::CompactionWait;
    use fusor_protocol::{Access, Billing, CompactionLink, Message, Role};
    use fusor_store::LiveLock;

    const KEY: &str = "openai:gpt-6-luna";

    fn session_with(write: impl FnOnce(&SessionStore, &LiveLock)) -> (SessionId, Summary) {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lead = start(&store, None);
        write(&store, &lead);
        let id = *lead.id();
        (
            id,
            Summary::from_session(&store, &id, &test_prices()).unwrap(),
        )
    }

    fn log_summary(events: &[LogEvent]) -> Summary {
        session_with(|store, lead| {
            for event in events {
                store.append(lead, event).unwrap();
            }
        })
        .1
    }

    fn tokens(n: u64) -> Usage {
        Usage {
            input: 100 * n,
            cache_read: 10 * n,
            output: n,
            ..Usage::default()
        }
    }

    fn plan_tokens(n: u64) -> Usage {
        let mut u = tokens(n);
        u.cache_writes.add(CacheTier::Auto, 2 * n);
        u
    }

    pub(crate) fn critic_request(
        store: &SessionStore,
        lead: &LiveLock,
        access: Access,
    ) -> fusor_protocol::critic::Request {
        use fusor_protocol::critic::{Limits, Request, RoundKey, Work};
        let blob = store.put_blob(lead, b"private").unwrap();
        let work = Work::Request { seq: 2, block: 0 };
        Request {
            key: RoundKey {
                lead_session: lead.id().to_string(),
                work,
                round: 1,
            },
            attempt: 1,
            revision: None,
            depth: Depth::Diff,
            limits: Limits::default(),
            context_percent: 75,
            window: 128_000,
            effort: Effort::High,
            model: ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6.3-astra".into(),
            },
            route: "openai".into(),
            access,
            omissions: "One file did not fit.".into(),
            partial: false,
            instructions: blob.clone(),
            message: blob.clone(),
            content_sha256: blob.sha256.clone(),
            evidence_sha256: blob.sha256,
            checks: Default::default(),
        }
    }

    /// One paid attempt and an interrupted retry, or one interrupted plan attempt.
    pub(crate) fn unfinished_critic(store: &SessionStore, lock: &LiveLock, access: Access) {
        let mut request = critic_request(store, lock, access);
        let append = |event| store.append(lock, &event).unwrap();
        append(LogEvent::CriticStarted {
            work: request.key.work,
            baseline: None,
            checkpoint: None,
            rounds: 1,
        });
        if access == Access::Metered {
            let first = append(LogEvent::CriticRequested {
                request: Box::new(request.clone()),
            });
            append(LogEvent::CriticFinished {
                request: first,
                usage: Some(tokens(1)),
                cost_usd: Some(Decimal::new(4, 2)),
                billing: None,
                duration_ms: 12,
                outcome: Outcome::Failure("dropped".into()),
                closed: false,
            });
            request.attempt = 2;
        }
        append(LogEvent::CriticRequested {
            request: Box::new(request),
        });
    }

    #[test]
    fn an_unfinished_critic_is_unknown_after_the_run_but_preserves_paid_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lock = start(&store, None);
        let id = *lock.id();
        unfinished_critic(&store, &lock, Access::Metered);
        let read = || Summary::from_session(&store, &id, &test_prices()).unwrap();
        let live = read();
        assert_eq!(live.total.cost_usd, Some(Decimal::new(4, 2)));
        assert_eq!(
            live.critic_json().unwrap()["failure_reasons"],
            json!(["dropped"])
        );
        // The end record closes any unfinished attempts even while the lock remains held.
        store
            .append(
                &lock,
                &LogEvent::SessionEnded {
                    outcome: fusor_protocol::SessionOutcome::Interrupted,
                },
            )
            .unwrap();
        let stopped = read();
        assert_eq!(stopped.known_usd, Decimal::new(4, 2));
        assert_eq!(stopped.total.cost_usd, None);
        let result = print_result(&id, &stopped, &test_prices());
        assert!(result["total_cost_usd"].is_null());
        assert!(result["fusor"]["critic"]["cost_usd"].is_null());
        assert_eq!(result["fusor"]["known_cost_usd"], "0.04");
        assert_eq!(result["fusor"]["critic"]["known_cost_usd"], "0.04");
        assert_eq!(result["fusor"]["critic"]["attempts"], 2);
        assert_eq!(
            result["fusor"]["critic"]["failure_reasons"],
            json!(["dropped", "interrupted"])
        );
        let stats = stats_json(&id, &stopped, &test_prices());
        assert!(stats["total"]["cost_usd"].is_null());
        assert_eq!(stats["total"]["known_cost_usd"], "0.04");
        let critic = &stats["critic_models"]["openai:gpt-6.3-astra"];
        assert!(critic["cost_usd"].is_null());
        assert_eq!(critic["known_cost_usd"], "0.04");
        for row in [
            &result["fusor"]["model_usage"]["openai:gpt-6.3-astra"],
            &stats["models"]["openai:gpt-6.3-astra"],
            &stats["providers"]["openai"],
        ] {
            assert!(row["cost_usd"].is_null());
            assert_eq!(row["known_cost_usd"], "0.04");
        }
        let text = stats_text(&id, &stopped, &test_prices());
        assert!(
            text.lines()
                .any(|line| line.starts_with("total ") && line.ends_with("unknown ($0.04 known)")),
            "{text}"
        );
    }

    #[test]
    fn an_unfinished_plan_critic_remains_unmetered() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lock = start(&store, None);
        let id = *lock.id();
        store.append(&lock, &turn("0.25", tokens(1))).unwrap();
        unfinished_critic(&store, &lock, Access::Plan);
        drop(lock);
        let s = Summary::from_session(&store, &id, &test_prices()).unwrap();
        assert_eq!(s.total.cost_usd, Some(Decimal::new(25, 2)));
        assert!(s.cost_issue.is_none());
        assert!(s.has_plan());
        let critic = s.critic_json().unwrap();
        assert_eq!(critic["billing"], "plan");
        assert!(critic.get("cost_usd").is_none());
        assert_eq!(critic["plan_usage"]["failed_attempts"], 1);
        assert_eq!(critic["plan_usage"]["turns"], 0);
    }

    #[test]
    fn a_metered_critic_without_usage_makes_spend_unknown_but_keeps_known_charges() {
        let (id, s) = session_with(|store, lead| {
            store.append(lead, &turn("0.25", tokens(1))).unwrap();
            let request = critic_request(store, lead, Access::Metered);
            let seq = store
                .append(
                    lead,
                    &LogEvent::CriticRequested {
                        request: Box::new(request),
                    },
                )
                .unwrap();
            store
                .append(
                    lead,
                    &LogEvent::CriticFinished {
                        request: seq,
                        usage: None,
                        cost_usd: None,
                        billing: None,
                        duration_ms: 5000,
                        outcome: Outcome::Failure("timed out".into()),
                        closed: true,
                    },
                )
                .unwrap();
        });
        assert_eq!(s.known_usd, Decimal::new(25, 2));
        assert_eq!(s.total.cost_usd, None);
        assert_eq!(
            s.cost_issue.as_deref(),
            Some("a metered critic attempt reported no usage")
        );
        let result = print_result(&id, &s, &test_prices());
        assert!(result["total_cost_usd"].is_null());
        assert!(result["fusor"]["critic"]["cost_usd"].is_null());
        assert!(
            crate::output::cost_line(&s, &test_prices())
                .contains("critic openai:gpt-6.3-astra unknown")
        );
    }

    #[test]
    fn print_reports_critic_attempts_and_plan_usage_without_an_amount() {
        let (id, s) = session_with(|store, lead| {
            let mut request = critic_request(store, lead, Access::Plan);
            for attempt in 1..=2 {
                request.attempt = attempt;
                let seq = store
                    .append(
                        lead,
                        &LogEvent::CriticRequested {
                            request: Box::new(request.clone()),
                        },
                    )
                    .unwrap();
                let event = LogEvent::CriticFinished {
                    request: seq,
                    usage: Some(plan_tokens(u64::from(attempt))),
                    cost_usd: None,
                    billing: Some(Billing::Plan),
                    duration_ms: 10,
                    outcome: if attempt == 1 {
                        Outcome::Failure("connection dropped".into())
                    } else {
                        Outcome::Findings(vec![])
                    },
                    closed: attempt == 2,
                };
                store.append(lead, &event).unwrap();
                store.append(lead, &event).unwrap();
            }
        });
        let result = print_result(&id, &s, &test_prices());
        let critic = &result["fusor"]["critic"];
        assert_eq!(critic["model"], "openai:gpt-6.3-astra");
        assert_eq!(critic["depth"], "diff");
        assert_eq!(critic["rounds"], 1);
        assert_eq!(critic["attempts"], 2);
        assert_eq!(critic["failure_reasons"], json!(["connection dropped"]));
        assert_eq!(critic["omissions"], json!(["One file did not fit."]));
        assert_eq!(critic["findings"], 0);
        assert_eq!(critic["usage"], json!(plan_tokens(3)));
        assert_eq!(critic["billing"], "plan");
        assert!(critic.get("cost_usd").is_none());
        assert_eq!(critic["plan_usage"]["turns"], 1);
        assert_eq!(critic["plan_usage"]["failed_attempts"], 1);
        assert_eq!(result["num_turns"], 0);
    }

    #[test]
    fn print_reports_a_skipped_critic_with_zero_rounds_and_no_attempts() {
        use fusor_protocol::critic::{Depth, Work};
        let (id, s) = session_with(|store, lead| {
            let model = ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6.3-astra".into(),
            };
            store
                .append(
                    lead,
                    &LogEvent::CriticChanged {
                        choice: "auto".into(),
                        source: "--critic-model".into(),
                        model: Some(model),
                        depth: Depth::Diff,
                        destination: Some("OpenAI".into()),
                        payer: Some(Access::Metered),
                    },
                )
                .unwrap();
            store
                .append(
                    lead,
                    &LogEvent::CriticSkipped {
                        work: Work::Request { seq: 2, block: 0 },
                        reason: "No changes.".into(),
                    },
                )
                .unwrap();
        });
        let result = print_result(&id, &s, &test_prices());
        let critic = &result["fusor"]["critic"];
        assert_eq!(critic["model"], "openai:gpt-6.3-astra");
        assert_eq!(critic["depth"], "diff");
        assert_eq!(critic["rounds"], 0);
        assert_eq!(critic["attempts"], 0);
        assert_eq!(critic["skip_reasons"], json!(["No changes."]));
        assert_eq!(critic["cost_usd"], "0");
    }

    // The deliberately nonzero cost catches every sum that ignores the mark.
    fn plan_turn(n: u64) -> LogEvent {
        let mut event = turn("9.99", plan_tokens(n));
        if let LogEvent::ModelTurn {
            billing, request, ..
        } = &mut event
        {
            *billing = Some(Billing::Plan);
            request.cache_tier = CacheTier::Auto;
            request.max_tokens = None;
        }
        event
    }

    fn plan_attempt(class: ErrorClass, usage: Option<Usage>) -> LogEvent {
        LogEvent::ProviderError {
            class,
            attempt: 1,
            model: Some(ModelRef {
                provider: ProviderId::OpenAi,
                model: LUNA.into(),
            }),
            usage,
            message: None,
            billing: Some(Billing::Plan),
            compaction: None,
        }
    }

    fn init(lead: &LiveLock) -> JournalEntry {
        JournalEntry::SessionInit {
            repo: "/repo".into(),
            harness_repo: "/h.git".into(),
            integration_ref: format!("refs/fusor/integration/{}", lead.id()),
            base: GitSha::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
            branch: BranchState::Branch("refs/heads/main".into()),
            attended: false,
            land: LandMode::InPlace,
            approve_exec_config: false,
            policy_hashes: BTreeMap::new(),
        }
    }

    fn moved(task: TaskId, from: TaskState, to: TaskState) -> JournalEntry {
        JournalEntry::TaskMoved {
            task,
            from,
            to,
            event: "test".into(),
            attempt: 0,
            elapsed: None,
        }
    }

    fn abandoned(store: &SessionStore, lead: &LiveLock, events: &[LogEvent]) {
        use TaskState::{Abandoned, Gates, Takeover};
        store.journal_append(lead, &init(lead)).unwrap();
        store
            .journal_append(lead, &moved(TaskId(1), Gates, Takeover))
            .unwrap();
        for event in events {
            store.append(lead, event).unwrap();
        }
        store
            .journal_append(lead, &moved(TaskId(1), Takeover, Abandoned))
            .unwrap();
    }

    fn mixed_session() -> (SessionId, Summary) {
        session_with(|store, lead| {
            let first = start(store, Some((lead, TaskId(1))));
            store.append(&first, &plan_turn(4)).unwrap();
            let second = start(store, Some((lead, TaskId(2))));
            store.append(&second, &turn("0.10", tokens(20))).unwrap();
            let failure = plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(2)));
            abandoned(store, lead, &[plan_turn(1), failure]);
            store.append(lead, &turn("0.25", tokens(10))).unwrap();
            let cancel = moved(TaskId(2), TaskState::Running, TaskState::Cancelled);
            store.journal_append(lead, &cancel).unwrap();
        })
    }

    fn compacting() -> LogEvent {
        LogEvent::CompactionStarted {
            reason: fusor_protocol::CompactionReason::Threshold,
            messages: 0,
            model: None,
            access: None,
            background: None,
        }
    }

    fn replaced() -> LogEvent {
        LogEvent::HistoryReplaced {
            id: None,
            join_reason: None,
            waited_ms: None,
            messages: 0,
            message: Message {
                role: Role::User,
                content: vec![],
            },
        }
    }

    fn prompt() -> LogEvent {
        LogEvent::HistoryMessage {
            review: None,
            skill_catalog: None,
            message: Message {
                role: Role::User,
                content: vec![fusor_protocol::ContentBlock::Text {
                    text: "prompt".into(),
                    extra: Default::default(),
                }],
            },
            instructions: None,
            typed: Some(vec![0]),
        }
    }

    fn snapshot(store: &SessionStore, lead: &LiveLock, name: &str, access: Access) -> u64 {
        store
            .append(
                lead,
                &LogEvent::CompactionStarted {
                    reason: CompactionReason::Threshold,
                    messages: 1,
                    model: Some(ModelRef {
                        provider: ProviderId::OpenAi,
                        model: name.into(),
                    }),
                    access: Some(access),
                    background: Some(true),
                },
            )
            .unwrap()
    }

    fn linked(id: u64, mut event: LogEvent) -> LogEvent {
        let link = Some(CompactionLink { id, messages: 1 });
        match &mut event {
            LogEvent::ModelTurn {
                request,
                compaction,
                ..
            } => {
                request.message_count = 2;
                *compaction = link;
            }
            LogEvent::ProviderError { compaction, .. } => *compaction = link,
            _ => unreachable!(),
        }
        event
    }

    fn ending(
        id: u64,
        disposition: Option<CompactionDisposition>,
        wait: CompactionWait,
    ) -> LogEvent {
        let (join_reason, waited_ms) = wait.fields();
        match disposition {
            Some(disposition) => LogEvent::CompactionClosed {
                id,
                disposition,
                join_reason,
                waited_ms,
            },
            None => LogEvent::HistoryReplaced {
                id: Some(id),
                messages: 1,
                join_reason,
                waited_ms,
                message: Message {
                    role: Role::User,
                    content: vec![],
                },
            },
        }
    }

    #[test]
    fn stats_distinguishes_ready_from_waited() {
        use CompactionDisposition::{Discarded, Failed};
        use CompactionReason::{Overflow, Requested, Threshold};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let wait = |reason, us| {
            let mut w = CompactionWait::default();
            w.add(reason, now, now + Duration::from_micros(us));
            w
        };
        let brief = wait(Threshold, 900);
        let mut interrupted = wait(Threshold, 3_700);
        let later = now + Duration::from_secs(60);
        interrupted.add(Requested, later, later + Duration::from_micros(5_600));
        assert_eq!(brief.fields(), (Some(Threshold), Some(0)));
        assert_eq!(interrupted.fields(), (Some(Threshold), Some(9)));
        let (id, s) = session_with(|store, lead| {
            store.append(lead, &prompt()).unwrap();
            store.append(lead, &turn("0.01", tokens(1))).unwrap();
            for (close, wait) in [
                (None, CompactionWait::default()),
                (None, brief),
                (None, interrupted),
                (Some(Failed), wait(Overflow, 4_000)),
                (Some(Discarded), wait(Requested, 8_000)),
                (Some(Discarded), CompactionWait::default()),
            ] {
                let id = snapshot(store, lead, LUNA, Access::Metered);
                let event = if close == Some(Failed) {
                    failed_attempt(tokens(1))
                } else {
                    turn("0.1", tokens(1))
                };
                store.append(lead, &linked(id, event)).unwrap();
                store.append(lead, &ending(id, close, wait)).unwrap();
            }
            // An error without its close is paid, but has no completed wait.
            let id = snapshot(store, lead, LUNA, Access::Metered);
            store
                .append(lead, &linked(id, failed_attempt(tokens(1))))
                .unwrap();
        });
        let prices = test_prices();
        assert_eq!((s.compactions, s.compactions_failed), (3, 1));
        assert_eq!(s.compaction_usd, Some(Decimal::new(500212, 6)));
        assert_eq!(
            stats_json(&id, &s, &prices)["compaction_waits"],
            json!({
                "completed":6, "installed_without_wait":1,
                "threshold":{"joined":2,"waited_ms":9},
                "overflow":{"joined":1,"waited_ms":4},
                "requested":{"joined":1,"waited_ms":8},
            })
        );
        let text = stats_text(&id, &s, &prices);
        for row in [
            "Background compactions: 6 completed, 1 installed without waiting",
            "threshold: 2 joined, 9 ms",
            "overflow: 1 joined, 4 ms",
            "requested: 1 joined, 8 ms",
        ] {
            assert!(text.contains(row), "{text}");
        }
        assert!(
            print_result(&id, &s, &prices)
                .get("compaction_waits")
                .is_none()
        );
    }

    #[test]
    fn a_cancelled_stream_is_not_a_completed_background_job() {
        let (id, s) = session_with(|store, lead| {
            store.append(lead, &prompt()).unwrap();
            let close = LogEvent::CompactionClosed {
                id: snapshot(store, lead, LUNA, Access::Metered),
                disposition: CompactionDisposition::Cancelled,
                join_reason: Some(CompactionReason::Threshold),
                waited_ms: Some(7),
            };
            store.append(lead, &close).unwrap();
        });
        let prices = test_prices();
        assert_eq!(s.compaction_waits.completed, 0);
        assert_eq!(s.compaction_waits.threshold.joined, 1);
        assert_eq!(s.compaction_waits.threshold.waited_ms, 7);
        assert!(
            stats_json(&id, &s, &prices)
                .get("compaction_waits")
                .is_none()
        );
        assert!(!stats_text(&id, &s, &prices).contains("Background compactions"));
    }

    #[test]
    fn an_uninstalled_plan_summary_restores_coverage_without_a_wait() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let lead = start(&store, None);
        let id = *lead.id();
        store.append(&lead, &prompt()).unwrap();
        let job = snapshot(&store, &lead, LUNA, Access::Plan);
        store.append(&lead, &linked(job, plan_turn(2))).unwrap();
        drop(lead);

        let prices = test_prices();
        let s = Summary::from_session(&store, &id, &prices).unwrap();
        assert_eq!((s.turns, s.compactions, s.compactions_failed), (1, 0, 0));
        assert_eq!(s.plan_usage[KEY].usage, plan_tokens(2));
        assert!(
            stats_json(&id, &s, &prices)
                .get("compaction_waits")
                .is_none()
        );
        let meter = fusor_agent::SpendMeter::new(None, None);
        let _lead = crate::launch::reopen(&store, &id, &prices, &meter, None).unwrap();
        assert_eq!(meter.spent(), Decimal::ZERO);
        assert!(meter.has_plan());
    }

    #[test]
    fn unused_summary_is_billed_once() {
        use CompactionDisposition::{Cancelled, Discarded, Failed, Rejected};
        let prices = test_prices();
        let dir = tempfile::tempdir().unwrap();
        let store = &SessionStore::open(dir.path()).unwrap();
        let lead = start(store, None);
        let append = |event| store.append(&lead, &event).unwrap();
        append(prompt());
        append(turn("0.01", tokens(1)));
        let cancelled = snapshot(store, &lead, LUNA, Access::Metered);
        append(ending(
            cancelled,
            Some(Cancelled),
            CompactionWait::default(),
        ));
        let id = snapshot(store, &lead, LUNA, Access::Metered);
        append(LogEvent::ModelSwitch {
            role: AgentRole::Lead,
            from: None,
            to: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-opus-5-5".into(),
            },
            fusion: None,
            profile: None,
            prompt_tokens: 0,
            estimate_usd: None,
            confirmed: true,
        });
        let mut ordinary = turn("0.02", tokens(2));
        if let LogEvent::ModelTurn { model, request, .. } = &mut ordinary {
            *model = "claude-opus-5-5".into();
            request.cache_tier = CacheTier::H1;
            request.message_count = 2;
        }
        append(ordinary);
        append(linked(id, turn("0.12", tokens(3))));
        append(ending(id, Some(Discarded), CompactionWait::default()));
        append(LogEvent::ToolCall {
            id: "c".into(),
            name: "Edit".into(),
            input: json!({}),
            decision: fusor_protocol::Decision::Allow,
        });
        let discarded = Summary::from_session(store, lead.id(), &prices).unwrap();
        assert_eq!(discarded.models[KEY].usage, tokens(4));
        assert_eq!(discarded.edits["anthropic:claude-opus-5-5"].calls, 1);
        assert!(
            stats_text(lead.id(), &discarded, &prices)
                .contains("Compactions: 0, 0 failed, cost 0.12 USD")
        );
        append(LogEvent::SessionResumed {
            model: ModelRef {
                provider: ProviderId::OpenAi,
                model: LUNA.into(),
            },
            fusor_version: "test".into(),
        });
        for (access, outcome, close) in [
            (Access::Metered, turn("0.24", tokens(4)), None),
            (Access::Metered, turn("0.48", tokens(5)), Some(Rejected)),
            (Access::Metered, failed_attempt(tokens(1)), Some(Failed)),
            (Access::Plan, plan_turn(2), Some(Discarded)),
            (
                Access::Plan,
                plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(3))),
                Some(Failed),
            ),
        ] {
            let id = snapshot(store, &lead, LUNA, access);
            append(linked(id, outcome));
            append(ending(id, close, CompactionWait::default()));
        }
        let known = Summary::from_session(store, lead.id(), &prices).unwrap();
        assert_eq!(
            (known.turns, known.compactions, known.compactions_failed),
            (6, 1, 3)
        );
        assert_eq!(known.plan_usage[KEY].usage, plan_tokens(5));
        assert_eq!(known.total.usage, tokens(16));
        assert_eq!(known.total.cost_usd, Some(Decimal::new(870106, 6)));
        assert_eq!(known.compaction_usd, Some(Decimal::new(840106, 6)));
        let log = store.read_log(lead.id()).unwrap();
        assert_eq!(
            fusor_agent::billed_costs(&log, &prices).sum::<Option<Decimal>>(),
            known.total.cost_usd
        );

        let id = snapshot(store, &lead, "unpriced", Access::Metered);
        let mut error = failed_attempt(tokens(1));
        if let LogEvent::ProviderError { model: Some(m), .. } = &mut error {
            m.model = "unpriced".into();
        }
        append(linked(id, error));
        append(ending(id, Some(Failed), CompactionWait::default()));
        let id = *lead.id();
        drop(lead);
        let s = Summary::from_session(store, &id, &prices).unwrap();
        assert_eq!((s.total.cost_usd, s.compaction_usd), (None, None));
        assert_eq!(s.known_usd, Decimal::new(870106, 6));
        assert!(stats_json(&id, &s, &prices)["compaction_usd"].is_null());
        let meter = fusor_agent::SpendMeter::new(None, None);
        let _reopened = crate::launch::reopen(store, &id, &prices, &meter, None).unwrap();
        assert_eq!(meter.spent(), s.known_usd);
        assert!(meter.has_plan());
    }

    #[test]
    fn a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum() {
        let (_, s) = mixed_session();
        let total = Decimal::new(35, 2);
        assert_eq!(s.total.cost_usd, Some(total));
        assert_eq!(s.known_usd, total);
        assert_eq!(s.sidekick_usd, Some(Decimal::new(10, 2)));
        assert_eq!(s.models[KEY], s.total);
        assert_eq!(s.total.usage, tokens(30));
        assert_eq!(s.wasted_usd, Some(Decimal::new(10, 2)));
        assert_eq!(s.turns, 4);
        let t = &s.plan_usage[KEY];
        assert_eq!((t.turns, t.failed, t.usage), (2, 1, plan_tokens(7)));

        let summaries = log_summary(&[
            compacting(),
            plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(2))),
            compacting(),
            plan_turn(1),
            replaced(),
        ]);
        assert_eq!(summaries.compaction_usd, Some(Decimal::ZERO));
        assert_eq!(
            (summaries.compactions, summaries.compactions_failed),
            (1, 1)
        );
    }

    /// A marked summary attempt, failed or completed, ends its compaction as a metered one
    /// does: the metered turn that follows is not the summary.
    #[test]
    fn a_marked_summary_attempt_ends_its_compaction() {
        let next = turn("0.25", tokens(1));
        let failed = plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(2)));
        let s = log_summary(&[compacting(), failed, next.clone()]);
        assert_eq!(s.compaction_usd, Some(Decimal::ZERO));
        let s = log_summary(&[compacting(), plan_turn(1), replaced(), next.clone()]);
        assert_eq!(s.compaction_usd, Some(Decimal::ZERO));
        // The same turn directly after the start is the summary, and is counted.
        let s = log_summary(&[compacting(), next]);
        assert_eq!(s.compaction_usd, Some(Decimal::new(25, 2)));
    }

    #[test]
    fn a_sidekicks_failed_plan_attempt_is_in_the_leads_tally() {
        let (_, s) = session_with(|store, lead| {
            let child = start(store, Some((lead, TaskId(1))));
            let failure = plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(3)));
            for event in [failure, plan_turn(1)] {
                store.append(&child, &event).unwrap();
            }
        });
        let t = &s.plan_usage[KEY];
        assert_eq!((t.turns, t.failed, t.usage), (1, 1, plan_tokens(4)));
    }

    #[test]
    fn a_plan_row_widens_the_model_column() {
        let mut event = plan_turn(1);
        if let LogEvent::ModelTurn { model, .. } = &mut event {
            *model = "gpt-6-luna-with-a-longer-name".into();
        }
        let (id, s) = session_with(|store, lead| {
            store.append(lead, &event).unwrap();
        });
        let text = stats_text(&id, &s, &test_prices());
        let table: Vec<_> = text
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("Prices"))
            .collect();
        assert_eq!(table.len(), 3, "{text}");
        assert!(table[1].starts_with("openai:gpt-6-luna-with-a-longer-name "));
        assert!(table[1].ends_with(" plan"));
        let width = table[0].chars().count();
        assert!(table.iter().all(|l| l.chars().count() == width), "{text}");
    }

    #[test]
    fn a_plan_stop_is_not_a_failed_attempt() {
        let s = log_summary(&[
            plan_attempt(ErrorClass::PlanLimit, Some(plan_tokens(1))),
            plan_attempt(ErrorClass::SignInEnded, Some(plan_tokens(2))),
            plan_attempt(ErrorClass::Overloaded, None),
        ]);
        assert_eq!(s.plan_usage[KEY].failed, 1);
        assert_eq!(s.plan_usage[KEY].usage, plan_tokens(3));
        let stop = log_summary(&[plan_attempt(ErrorClass::PlanLimit, None)]);
        assert!(stop.has_plan());
        assert_eq!(stop.plan_usage[KEY].failed, 0);
        assert_eq!((stop.turns, stop.plan_turns()), (0, 0));
    }

    #[test]
    fn an_unread_log_keeps_the_plan_flag() {
        let spend = Decimal::new(42, 2);
        let s = Summary::unread(spend, true);
        assert!(s.has_plan());
        assert!(s.plan_usage.is_empty());
        // With no tally there is no plan row to print, and no count to state.
        let (id, prices) = (session_with(|_, _| ()).0, test_prices());
        assert!(!stats_text(&id, &s, &prices).contains("ChatGPT plan"));
        assert!(stats_json(&id, &s, &prices).get("plan_models").is_none());
        assert_eq!(
            Summary::unread(spend, false),
            Summary {
                known_usd: spend,
                total: Tally {
                    cost_usd: Some(spend),
                    known: Some(spend),
                    ..Tally::default()
                },
                ..Summary::default()
            }
        );
    }

    #[test]
    fn a_plan_only_models_edits_are_on_its_plan_entry() {
        let mut events = vec![plan_turn(1)];
        for (id, is_error) in [("ok", false), ("bad", true)] {
            events.push(LogEvent::ToolCall {
                id: id.into(),
                name: "Edit".into(),
                input: json!({}),
                decision: fusor_protocol::Decision::Allow,
            });
            events.push(LogEvent::ToolResult {
                id: id.into(),
                content: "result".into(),
                pointer: None,
                pointer_source: None,
                skill_activation: None,
                is_error,
                duration_ms: 1,
            });
        }
        let s = log_summary(&events);
        assert!(s.models_json(true).get(KEY).is_none());
        assert_eq!(s.plan_json()[KEY]["edit_calls"], 2);
        assert_eq!(s.plan_json()[KEY]["edit_failures"], 1);

        events.push(turn("0.25", tokens(1)));
        let s = log_summary(&events);
        assert_eq!(s.models_json(true)[KEY]["edit_calls"], 2);
        assert_eq!(s.models_json(true)[KEY]["edit_failures"], 1);
        assert!(s.plan_json()[KEY].get("edit_calls").is_none());
        assert!(s.plan_json()[KEY].get("edit_failures").is_none());
    }

    #[test]
    fn a_plan_model_without_a_price_row_leaves_the_total_a_number() {
        for marked in [true, false] {
            let mut success = plan_turn(1);
            let mut failure = plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(2)));
            if let LogEvent::ModelTurn { model, billing, .. } = &mut success {
                *model = "no-such-model".into();
                *billing = marked.then_some(Billing::Plan);
            }
            if let LogEvent::ProviderError {
                model: Some(m),
                billing,
                ..
            } = &mut failure
            {
                m.model = "no-such-model".into();
                *billing = marked.then_some(Billing::Plan);
            }
            let (_, s) = session_with(|store, lead| abandoned(store, lead, &[success, failure]));
            assert_eq!(s.total.cost_usd, marked.then_some(Decimal::ZERO));
            assert_eq!(s.cost_issue.is_none(), marked);
            assert_eq!(s.wasted_usd, marked.then_some(Decimal::ZERO));
        }
    }

    #[test]
    fn a_model_used_both_ways_is_tallied_twice() {
        let s = log_summary(&[turn("0.25", tokens(1)), plan_turn(2)]);
        assert_eq!(s.models[KEY].usage, tokens(1));
        assert_eq!(s.plan_usage[KEY].usage, plan_tokens(2));
    }

    #[test]
    fn a_marked_turn_is_not_an_unexpected_tier() {
        let mut event = plan_turn(1);
        if let LogEvent::ModelTurn { usage, .. } = &mut event {
            *usage = tokens(1);
        }
        assert!(
            log_summary(std::slice::from_ref(&event))
                .unexpected_tiers
                .is_empty()
        );
        if let LogEvent::ModelTurn { billing, .. } = &mut event {
            *billing = None;
        }
        assert!(!log_summary(&[event]).unexpected_tiers.is_empty());
    }

    fn delegated_compaction(marked: bool) -> (SessionId, Summary) {
        session_with(|store, lead| {
            store.journal_append(lead, &init(lead)).unwrap();
            store.append(lead, &turn("0.25", tokens(1))).unwrap();
            let child = start(store, Some((lead, TaskId(1))));
            let mut summary = plan_turn(1);
            if !marked && let LogEvent::ModelTurn { billing, .. } = &mut summary {
                *billing = None;
            }
            store.append(&child, &summary).unwrap();
            let cancel = moved(TaskId(1), TaskState::Running, TaskState::Cancelled);
            store.journal_append(lead, &cancel).unwrap();
            for event in [compacting(), summary, replaced()] {
                store.append(lead, &event).unwrap();
            }
        })
    }

    #[test]
    fn no_output_shows_a_dollar_figure_for_a_plan_model() {
        use crate::output::cost_line;

        let prices = test_prices();
        let (id, s) = mixed_session();
        let text = stats_text(&id, &s, &prices);
        let stats = stats_json(&id, &s, &prices);
        let cost = cost_line(&s, &prices);
        let result = print_result(&id, &s, &prices);

        let rows: Vec<_> = text
            .lines()
            .skip(2)
            .take(4)
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(
            rows,
            [
                "openai:gpt-6-luna 3000 300 30 0.35",
                "subtotal openai 3000 300 30 0.35",
                "openai:gpt-6-luna 700 14 70 7 plan",
                "total 3000 0 300 30 0.35",
            ]
        );
        assert!(text.lines().nth(1).unwrap().contains("write auto"));
        assert!(text.contains("Prices as of 2099-01-01\nChatGPT plan: 2 turns, 1 failed attempt. No dollar figure. These rows are in no subtotal, not in the total, and in no spend line below."));
        assert!(text.lines().any(|l| l == "Sidekick spend: 0.10 metered"));
        assert!(text.lines().any(|l| l == "Wasted spend: 0.10 metered"));
        assert_eq!(
            cost,
            "fusor: cost $0.35 metered: lead openai:gpt-6-luna $0.25, sidekick openai:gpt-6-luna $0.10 · 2 turns on your ChatGPT plan (no dollar figure); prices as of 2099-01-01"
        );

        let mut tally = json!({"turns":2, "failed_attempts":1, "input":700,
            "cache_read":70, "output":7, "cache_writes":{"auto":14}});
        assert_eq!(result["fusor"]["plan_usage"], json!({KEY: tally}));
        tally["billing"] = json!("plan");
        assert_eq!(stats["plan_models"], json!({KEY: tally}));
        assert_eq!(stats["models"][KEY]["cost_usd"], "0.35");
        assert_eq!(stats["providers"]["openai"], stats["total"]);
        assert_eq!(stats["total"]["input"], 3000);
        assert_eq!(result["total_cost_usd"], 0.35);
        assert_eq!(result["num_turns"], 4);
        assert_eq!(result["usage"]["input_tokens"], 3000);
        assert_eq!(result["fusor"]["cost_by_model"], json!({KEY: "0.35"}));
        assert_eq!(result["fusor"]["model_usage"], stats["models"]);
        assert_eq!(result["fusor"]["total_cost_usd"], "0.35");
        assert_eq!(result["fusor"]["sidekick_usd"], "0.10");

        let only = log_summary(&[plan_turn(1)]);
        assert_eq!(
            cost_line(&only, &prices),
            "fusor: cost $0 metered · 1 turn on your ChatGPT plan (no dollar figure); prices as of 2099-01-01"
        );
        let only_text = stats_text(&id, &only, &prices);
        assert!(only_text.contains("ChatGPT plan: 1 turn. No dollar figure."));
        assert!(
            only_text
                .lines()
                .any(|l| l == "Wasted spend: n/a (no delegation)")
        );
        let only_json = print_result(&id, &only, &prices);
        assert_eq!(only_json["total_cost_usd"], 0.0);
        assert_eq!(only_json["fusor"]["cost_by_model"], json!({}));
        assert_eq!(only_json["fusor"]["plan_usage"][KEY]["turns"], 1);

        let (zero_id, zero) = delegated_compaction(true);
        let zero_text = stats_text(&zero_id, &zero, &prices);
        for line in [
            "Sidekick spend: 0 metered",
            "Wasted spend: 0 metered",
            "Compactions: 1, 0 failed, cost 0 USD metered",
        ] {
            assert!(zero_text.lines().any(|l| l == line), "{zero_text}");
        }
        assert!(
            zero_text.contains("in no subtotal, not in the total, and in no spend line below.")
        );
        let mut unknown = Summary {
            sidekick_usd: None,
            wasted_usd: None,
            compaction_usd: None,
            delegation_share: Some(1.0),
            ..zero.clone()
        };
        unknown.total.cost_usd = None;
        let partial = cost_line(&unknown, &prices);
        assert!(
            partial.starts_with("fusor: cost unknown: lead openai:gpt-6-luna $0.25 metered ·"),
            "{partial}"
        );
        let unknown_text = stats_text(&zero_id, &unknown, &prices);
        for line in [
            "Sidekick spend: unknown",
            "Wasted spend: unknown",
            "Compactions: 1, 0 failed, cost unknown USD",
        ] {
            assert!(unknown_text.lines().any(|l| l == line), "{unknown_text}");
        }
        let (other, unmarked) = delegated_compaction(false);
        let control = stats_text(&other, &unmarked, &prices);
        for line in [
            "Sidekick spend: 9.99",
            "Wasted spend: 9.99",
            "Compactions: 1, 0 failed, cost 9.99 USD",
        ] {
            assert!(control.lines().any(|l| l == line), "{control}");
        }

        let failed = log_summary(&[plan_attempt(ErrorClass::Overloaded, Some(plan_tokens(1)))]);
        let failed_cost = cost_line(&failed, &prices);
        assert_eq!(
            failed_cost,
            "fusor: cost $0 metered · ChatGPT plan attempts are not in this figure; prices as of 2099-01-01"
        );
        let spend = Decimal::new(42, 2);
        let unread = Summary::unread(spend, true);
        let unread_cost = cost_line(&unread, &prices);
        assert_eq!(
            unread_cost,
            "fusor: cost $0.42 metered · ChatGPT plan turns are not in this figure; prices as of 2099-01-01"
        );
        assert_eq!(
            print_result(&id, &unread, &prices)["fusor"].get("plan_usage"),
            Some(&Value::Null)
        );
        let key_only = Summary::unread(spend, false);
        assert_eq!(
            cost_line(&key_only, &prices),
            "fusor: cost $0.42; prices as of 2099-01-01"
        );
        assert!(
            print_result(&id, &key_only, &prices)["fusor"]
                .get("plan_usage")
                .is_none()
        );

        // Every store of this test with plan work, in each of its four outputs.
        let table_note =
            "These rows are in no subtotal, not in the total, and in no spend line below.";
        // A dollar figure is qualified when ` metered` follows it.
        let qualified = |line: &str, at: usize| {
            let rest = &line[at..];
            let end = rest.find([' ', ',', ':', ';']).unwrap_or(rest.len());
            rest[end..].starts_with(" metered")
        };
        for (id, s) in [
            (&id, &s),
            (&id, &only),
            (&zero_id, &zero),
            (&zero_id, &unknown),
            (&id, &failed),
            (&id, &unread),
        ] {
            let text = stats_text(id, s, &prices);
            let cost = cost_line(s, &prices);
            let stats = stats_json(id, s, &prices).to_string();
            let result = print_result(id, s, &prices).to_string();
            for output in [&text, &cost, &stats, &result] {
                for word in ["free", "included", "$0.00"] {
                    assert!(!output.contains(word), "{word}: {output}");
                }
            }
            // The cost line: its total says `metered`, or with no total each role amount.
            let total = "fusor: cost ".len();
            assert!(cost.starts_with("fusor: cost "), "{cost}");
            if cost[total..].starts_with('$') {
                assert!(qualified(&cost, total), "{cost}");
            } else {
                assert!(
                    cost.match_indices('$').all(|(at, _)| qualified(&cost, at)),
                    "{cost}"
                );
            }
            // `fusor stats` reads the log or fails: it never prints an unread summary.
            if s.plan_unread {
                continue;
            }
            // The stats text, by the prefix of each line that prints money: a spend line
            // says `metered` after its figure, and a subtotal or the total sits in the
            // table whose note names the plan rows it leaves out.
            let mut money_lines = 0;
            for line in text.lines() {
                let spend = ["Sidekick spend: ", "Wasted spend: ", "Compactions: "];
                if spend.iter().any(|p| line.starts_with(p)) {
                    money_lines += 1;
                    assert!(
                        line.ends_with(" metered")
                            || line.contains(" unknown")
                            || line.ends_with(" n/a (no delegation)"),
                        "{line}"
                    );
                }
                if line.starts_with("total ") || line.starts_with("  subtotal ") {
                    money_lines += 1;
                    assert!(text.contains(table_note), "{text}");
                }
            }
            // At least the total, the sidekick spend and the wasted spend.
            assert!(money_lines >= 3, "{text}");
        }
    }

    #[test]
    fn golden_price_dates_in_stats_and_print_json() {
        use crate::headless::OutputFormat;
        use crate::output::{RunInfo, cost_line, result_json};
        use fusor_agent::TurnOutcome;

        let id = "019f1249-592a-7522-8f05-01ca8dd70bf6".parse().unwrap();
        let prices = load_price_table(
            r#"{"as_of":"2000-02-29","source":"test","models":{}}"#,
            None,
        )
        .unwrap();
        let summary = Summary::default();
        let stats = stats_json(&id, &summary, &prices);
        let result = result_json(
            OutputFormat::Json,
            &TurnOutcome::Interrupted,
            &id,
            42,
            &summary,
            &prices,
            &RunInfo {
                fallback: None,
                delegation: "off: --no-delegate",
                profile: "test",
                approve_exec_config: false,
                report: None,
                plan_stop: None,
                openai_key: false,
                own_sidekick: false,
                unfinished: &[],
                landings: &[],
                pending: &[],
            },
        );
        assert_eq!(
            stats.to_string(),
            concat!(
                r#"{"session_id":"019f1249-592a-7522-8f05-01ca8dd70bf6","turns":0,"models":{},"#,
                r#""providers":{},"total":{"input":0,"cache_write_5m":0,"cache_write_1h":0,"#,
                r#""cache_read":0,"output":0,"cost_usd":"0","cache_writes":{}},"#,
                r#""cold_resumes":{"count":0,"turns":[]},"unexpected_misses":[],"#,
                r#""child_sessions":0,"unreadable_sessions":[],"sidekick_usd":null,"#,
                r#""wasted_spend_usd":null,"delegation_share":null,"router_overrides":null,"#,
                r#""compactions":0,"compactions_failed":0,"compaction_usd":null,"#,
                r#""lead_only_range_usd":null,"prices":{"as_of":"2000-02-29","stale":true}}"#,
            ),
        );
        assert_eq!(
            result.to_string(),
            concat!(
                r#"{"type":"result","subtype":"error_during_execution","is_error":true,"#,
                r#""result":"interrupted","session_id":"019f1249-592a-7522-8f05-01ca8dd70bf6","#,
                r#""num_turns":null,"duration_ms":42,"total_cost_usd":0.0,"usage":null,"#,
                r#""fusor":{"total_cost_usd":"0","model_usage":null,"cost_by_model":null,"#,
                r#""prices_as_of":"2000-02-29","prices":{"as_of":"2000-02-29","stale":true},"#,
                r#""outcome":{"kind":"interrupted","exit_code":130},"landed":[],"held":[],"#,
                r#""sidekick_usd":null,"delegation":"off: --no-delegate","profile":"test","#,
                r#""approve_exec_config":false}}"#,
            ),
        );
        assert_eq!(
            cost_line(&summary, &prices),
            r#"fusor: cost $0; prices as of 2000-02-29 (estimate may be stale)"#,
        );
    }

    #[test]
    fn unlistable_sessions_make_wasted_spend_unknown() {
        // PR #57 review: when the sidekick sessions cannot be listed, none of their spend is
        // known, so wasted spend is unknown too, never a figure from no sessions. A
        // `sessions/` that can be entered but not listed fails `children()` while the
        // lead's own log still opens. (The store resets the mode on open, so the binary
        // cannot be made to see this.)
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let meta = SessionMeta {
            created_at: Timestamp::now(),
            cwd: PathBuf::from("/tmp"),
            project_root: PathBuf::from("/tmp"),
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-opus-5-5".into(),
            },
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: fusor_protocol::CacheTier::H1,
            unattended: true,
            fusor_version: "0.0.1".into(),
            parent: None,
            role: AgentRole::Lead,
            approve_exec_config: false,
        };
        let (id, lock) = store.create_session(&meta).unwrap();
        store
            .append(&lock, &LogEvent::SessionStarted { meta })
            .unwrap();
        let init = JournalEntry::SessionInit {
            repo: "/tmp/repo".into(),
            harness_repo: "/tmp/h.git".into(),
            integration_ref: format!("refs/fusor/integration/{id}"),
            base: GitSha::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
            branch: BranchState::Branch("refs/heads/main".into()),
            attended: false,
            land: LandMode::InPlace,
            approve_exec_config: false,
            policy_hashes: BTreeMap::new(),
        };
        store.journal_append(&lock, &init).unwrap();
        drop(lock);
        let prices = prices(std::path::Path::new("/nonexistent-fusor-home")).unwrap();
        let listed = Summary::from_session(&store, &id, &prices).unwrap();
        assert_eq!(listed.wasted_usd, Some(Decimal::ZERO));

        let sessions = dir.path().join("sessions");
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o300)).unwrap();
        let s = Summary::from_session(&store, &id, &prices);
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
        let s = s.unwrap();
        assert_eq!(s.total.cost_usd, None);
        assert_eq!(s.sidekick_usd, None);
        assert_eq!(s.wasted_usd, None);
    }
}
