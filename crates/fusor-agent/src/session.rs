//! The lead session: the model loop, tool calls through the policy, logging and limits.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use fusor_config::{InstructionFile, OnDemand, ParseReport, ReadFs, StdFs};
use fusor_policy::{
    GrantScope, LEAD_TOOLS, PermissionMode, Policy, PolicyOverlay, ToolCall, evaluate,
};
use fusor_protocol::critic::{Call, Depth, LandingMark, Ran};
use fusor_protocol::journal::AnswerSource;
use fusor_protocol::task::TaskId;
use fusor_protocol::{
    AgentRole, AskClass, Billing, CacheIntent, CacheTier, CompactionDisposition, CompactionLink,
    CompactionReason, ContentBlock, Decision, Effort, ErrorClass, InstructionPlacement, LogEvent,
    Message, ModelRef, ParentRef, ProviderId, RequestMeta, Role, SessionMeta, SessionOutcome,
    SkillActivation, SkillPlacement, StopReason, Timestamp, ToolSpec, UndeliveredEvent, Usage,
    timestamp,
};
use fusor_provider::anthropic::INVALID_JSON_KEY;
use fusor_provider::cache::family;
use fusor_provider::errors::{RetryAction, retry_action};
use fusor_provider::prefix::prefix_bytes;
use fusor_provider::pricing::{ModelPrice, PriceError, PriceTable, turn_cost};
use fusor_provider::retry::{Clock, RateLimitWaits, RetryPolicy, with_retries};
use fusor_provider::{
    Access, Destination, ModelRequest, Provider, ProviderError, StreamEvent, SystemBlock,
};
use fusor_secrets::Scanner;
use fusor_store::{LiveLock, SessionId, SessionStore, StoreError};
use fusor_tools::envelope::{Nonces, page_cap, withheld_notice};
use fusor_tools::reap::TaskMark;
use fusor_tools::{
    Captured, ProcessGroups, StoredBlobs, TimeoutCap, ToolCtx, ToolOutput, ToolRegistry, cap_output,
};
use futures::StreamExt;
use rust_decimal::Decimal;
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::TaskRole;
use crate::approval::{Answer, Answered, ApprovalDetails, ApprovalRequest, Approver, Asker};
use crate::changes::{self, Tracker};
use crate::compact::{CONTINUE, Compactor, instruction};
use crate::critic::task_of;
use crate::inbox::{Inbox, LeadEvent, Pause, TurnInterrupt};
use crate::live::{ContextReading, LiveEvent, SwitchDrop};
use crate::meter::SpendMeter;
use crate::prompt::{env_facts, instruction_text, lead_system_prompt};
use crate::rebuild::{Replay, replace_history};
use crate::scanning::redact_framed;
use crate::size;
use crate::skill_history::SkillHistory;

mod compaction;
mod review;
mod skill_shell;
mod skills;
#[cfg(test)]
use compaction::Preparation;
use compaction::{Background, Boundary};
use skills::SessionSkills;

/// The tools whose `file_path` or `path` input brings in on-demand instruction files.
const FILE_TOOLS: [&str; 6] = ["Read", "Write", "Edit", "Glob", "Grep", "apply_patch"];

/// The most characters of a provider error's message logged. The message is redacted
/// first, so a cut never leaves part of a secret.
const PROVIDER_MESSAGE_CHARS: usize = 2_000;

/// The lead's model and limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadConfig {
    pub model: ModelRef,
    /// What the session starts with. [`EffortSwitch`] changes it while it runs.
    pub effort: Effort,
    pub max_tokens: u32,
    pub cache_intent: CacheIntent,
    /// The most model turns in the session.
    pub max_turns: Option<u32>,
    /// The limit of the lead's meter. The session reads only `SessionDeps.meter`; the caller
    /// builds the lead's meter with this as its limit.
    pub budget_usd: Option<Decimal>,
    pub retry: RetryPolicy,
    /// The most characters one tool result holds.
    pub cap_chars: usize,
    /// The tool whose successful call ends the session's work, such as a sidekick's `Report`.
    pub final_tool: Option<&'static str>,
    pub role: AgentRole,
    /// Whether the lead tools are registered: `delegation.md` is then sent as a second
    /// system block (Ruling 77).
    pub delegation: bool,
    /// The prompt size, in tokens, at which the session compacts its history before the
    /// next request ([`crate::compact_at`]); `None` compacts only on a context overflow.
    pub compact_at: Option<u64>,
    /// Whether this lead may start a summary ahead of the threshold.
    pub compact_background: bool,
}

impl LeadConfig {
    /// The `max_tokens` the lead sends.
    pub const DEFAULT_MAX_TOKENS: u32 = 64_000;

    /// The tier in force for the current model, including its upstream on OpenRouter.
    pub fn cache_tier(&self) -> CacheTier {
        family(self.model.provider, &self.model.model).resolve(self.cache_intent)
    }

    /// The metadata of a session run with this config, for the caller to create it with
    /// (Ruling 65).
    pub fn meta(
        &self,
        cwd: &Path,
        project_root: &Path,
        unattended: bool,
        now: Timestamp,
        role: AgentRole,
        parent: Option<ParentRef>,
    ) -> SessionMeta {
        SessionMeta {
            created_at: now,
            cwd: cwd.to_path_buf(),
            project_root: project_root.to_path_buf(),
            model: self.model.clone(),
            effort: self.effort,
            cache_intent: self.cache_intent,
            cache_tier: self.cache_tier(),
            unattended,
            fusor_version: env!("CARGO_PKG_VERSION").to_owned(),
            parent,
            role,
            approve_exec_config: false,
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The model ended its turn; `text` is its final message's text.
    Completed {
        text: String,
    },
    /// The model hit `max_tokens` outside a tool call.
    Truncated,
    Refused,
    MaxTurns,
    BudgetReached,
    /// Only the user can fix it: spend cap, credits, key, retired model, or a rate limit
    /// longer than the retry policy waits.
    Paused {
        class: ErrorClass,
    },
    Failed {
        class: ErrorClass,
    },
    Interrupted,
    /// The session's final tool succeeded with this input and nothing resumed it.
    Reported {
        report: Value,
    },
}

impl From<&TurnOutcome> for SessionOutcome {
    fn from(o: &TurnOutcome) -> Self {
        match o {
            TurnOutcome::Completed { .. } => Self::Completed,
            TurnOutcome::Truncated => Self::Truncated,
            TurnOutcome::Refused => Self::Refused,
            TurnOutcome::MaxTurns => Self::MaxTurns,
            TurnOutcome::BudgetReached => Self::BudgetReached,
            TurnOutcome::Paused { class } => Self::Paused {
                class: class.clone(),
            },
            TurnOutcome::Failed { class } => Self::Failed {
                class: class.clone(),
            },
            TurnOutcome::Interrupted => Self::Interrupted,
            TurnOutcome::Reported { .. } => Self::Reported,
        }
    }
}

/// A session the caller already created in the store (Ruling 65). Only the store makes one,
/// through [`CreatedSession::lead`] or [`CreatedSession::child`], so its id, lock and meta
/// always agree with what the store wrote. A clone shares the same lock, so the supervisor can
/// journal into the lead's session while the lead's `Session` holds it too (Ruling 65).
#[derive(Clone)]
pub struct CreatedSession {
    /// All holders of this lock must claim from the same set of rounds.
    reviews: Arc<Mutex<crate::critic::Book>>,
    /// Models chosen before the session, logged once it has started.
    choices: Vec<LogEvent>,
    rounds: u8,
    /// Where to capture from, and whether to from the first request.
    snapshots: Option<(fusor_config::ConfigPaths, fusor_config::TrustState, bool)>,
    skills: Option<crate::SharedSkills>,
    task_skills: Option<crate::TaskSkills>,
    task_role: Option<TaskRole>,
    id: SessionId,
    lock: Arc<LiveLock>,
    meta: SessionMeta,
}

impl CreatedSession {
    /// Creates a lead session with `store.create_session`, which refuses a meta that names a
    /// parent.
    pub fn lead(store: &SessionStore, meta: SessionMeta) -> Result<Self, StoreError> {
        let (id, lock) = store.create_session(&meta)?;
        Ok(Self {
            id,
            lock: Arc::new(lock),
            meta,
            skills: None,
            task_skills: None,
            task_role: None,
            snapshots: None,
            reviews: Arc::default(),
            choices: vec![],
            rounds: 1,
        })
    }

    /// Creates a child session of the session `parent` locks, with
    /// `store.create_child_session`.
    pub fn child(
        store: &SessionStore,
        parent: &LiveLock,
        meta: SessionMeta,
    ) -> Result<Self, StoreError> {
        let (id, lock) = store.create_child_session(parent, &meta)?;
        Ok(Self {
            id,
            lock: Arc::new(lock),
            meta,
            skills: None,
            task_skills: None,
            task_role: None,
            snapshots: None,
            reviews: Arc::default(),
            choices: vec![],
            rounds: 1,
        })
    }

    /// Opens the existing lead session `id` again, to continue it, taking its live lock with
    /// `store.lock_session`. A lock another process (or this one) holds is refused: the
    /// session is open elsewhere.
    pub fn reopen(store: &SessionStore, id: &SessionId) -> Result<Self, StoreError> {
        let meta = store.meta(id)?;
        let lock = store
            .lock_session(id)?
            .ok_or(StoreError::OpenElsewhere(*id))?;
        if meta.parent.is_none() {
            store.discard_child_scout_indexes(&lock)?;
        }
        Ok(Self {
            id: *id,
            lock: Arc::new(lock),
            meta,
            skills: None,
            task_skills: None,
            task_role: None,
            snapshots: None,
            reviews: Arc::default(),
            choices: vec![],
            rounds: 1,
        })
    }

    /// Snapshot discovery is lazy and independent of the delegation decision. Unless
    /// `selected`, nothing is captured until a chat chooses a critic.
    pub fn with_snapshots(
        mut self,
        paths: fusor_config::ConfigPaths,
        trust: fusor_config::TrustState,
        selected: bool,
    ) -> Self {
        self.snapshots = (self.meta.parent.is_none() && self.meta.role == AgentRole::Lead)
            .then_some((paths, trust, selected));
        self
    }

    /// Attach the checked review client to a lead with request snapshots.
    pub fn with_critic(self, client: impl Into<Arc<crate::critic::Client>>) -> Self {
        if self.snapshots.is_some() {
            guard(&self.reviews).client = Some(client.into());
        }
        self
    }

    /// Use the model selected for this run, which can differ from the
    /// session's original model. Supervisor startup shares the same lock.
    pub fn set_resume_model(&self, model: &ModelRef) {
        guard(&self.reviews).lead = Some(model.clone());
    }

    /// Record count and byte offset before the supervisor opened this run.
    /// Chat replays only earlier records. A stream includes the recovery writes.
    pub fn preloaded_log_start(&self) -> Option<(usize, u64)> {
        guard(&self.reviews).preloaded_start()
    }

    /// Restore claims before a supervisor restarts tasks. The conversation
    /// itself is restored later, using this same live lock and book.
    pub fn task_critic(
        &self,
        store: Arc<SessionStore>,
        nonces: Arc<Nonces>,
        resuming: bool,
    ) -> Result<Option<crate::critic::TaskCritic>, StoreError> {
        if resuming {
            let mut book = guard(&self.reviews);
            let enabled = book.client.is_some();
            book.preload(&store, &self.lock, &self.meta.model, enabled)?;
        }
        if self.snapshots.is_none() {
            return Ok(None);
        }
        let rounds = Arc::new(crate::critic::Rounds::new(
            store,
            self.lock.clone(),
            self.reviews.clone(),
            self.meta.role,
            nonces,
            vec![],
        ));
        Ok(Some(crate::critic::TaskCritic {
            rounds,
            allowance: self.rounds,
        }))
    }

    /// Log the resolved choice immediately after opening the lead log.
    pub fn with_critic_choice(mut self, event: LogEvent) -> Self {
        if self.meta.role == AgentRole::Lead && matches!(event, LogEvent::CriticChanged { .. }) {
            self.choices.push(event);
        }
        self
    }

    /// Log the sidekick, or None, that was picked before a new session, so that a resume
    /// starts on it.
    pub fn with_sidekick_choice(mut self, event: LogEvent) -> Self {
        if self.meta.role == AgentRole::Lead
            && matches!(
                event,
                LogEvent::ModelSwitch {
                    role: AgentRole::Sidekick,
                    ..
                } | LogEvent::RoleDisabled {
                    role: AgentRole::Sidekick,
                    ..
                }
            )
        {
            self.choices.push(event);
        }
        self
    }

    /// Applies to new work only. Existing work keeps its original allowance.
    pub fn with_critic_rounds(mut self, rounds: u8) -> Self {
        self.rounds = rounds;
        self
    }

    /// Bind only a lead to the catalog selected at launch under the current trust decision.
    pub fn with_skills(mut self, catalog: impl Into<crate::SharedSkills>) -> Self {
        if self.meta.parent.is_none() && self.meta.role == AgentRole::Lead {
            self.skills = Some(catalog.into());
        }
        self
    }

    /// The skills of this lead's session, which its tasks choose from.
    pub fn skills(&self) -> Option<&crate::SharedSkills> {
        self.skills.as_ref()
    }

    /// Give a sidekick or scout what [`crate::TaskSkills::find`] found for it.
    pub fn with_task_skills(mut self, skills: crate::TaskSkills) -> Self {
        if self.meta.parent.is_some() {
            self.task_skills = Some(skills);
        }
        self
    }

    /// Give a sidekick or scout the instructions and limits of its role.
    pub fn with_task_role(mut self, role: TaskRole) -> Self {
        if self.meta.parent.is_some() {
            self.task_role = Some(role);
        }
        self
    }

    pub fn id(&self) -> &SessionId {
        &self.id
    }

    pub fn lock(&self) -> &Arc<LiveLock> {
        &self.lock
    }

    pub fn meta(&self) -> &SessionMeta {
        &self.meta
    }
}

/// What a session is built from.
///
/// `on_demand` is `Some` only when the project root is trusted; with `None`, nested
/// instruction files never load. `cwd` and `project_root` are in the same lexical form as
/// the `ConfigPaths` that `on_demand` was built from.
///
/// With no inbox, `session`, `parent_env`, `timeout_cap`, `system`, `stored` and `nonces`
/// all `None`, and `LeadConfig.delegation` false, a session behaves as M0's lead, except
/// that the scanner's format rules redact tool results and runtime events (Ruling S10).
pub struct SessionDeps {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolRegistry,
    pub policy: Policy,
    pub store: Arc<SessionStore>,
    pub prices: PriceTable,
    pub instructions: Vec<InstructionFile>,
    pub on_demand: Option<OnDemand>,
    pub groups: Arc<ProcessGroups>,
    pub clock: Arc<dyn Clock>,
    pub cwd: PathBuf,
    pub project_root: PathBuf,
    /// The session to run in; `None` creates one from `LeadConfig::meta`.
    pub session: Option<CreatedSession>,
    /// Answers every Ask the policy leaves.
    pub approver: Arc<dyn Approver>,
    /// Applied to `policy` at every tool call, so a change takes effect on the next call.
    pub overlay: Arc<PolicyOverlay>,
    /// Events between requests, and what the session waits on instead of stopping.
    pub inbox: Option<Arc<dyn Inbox>>,
    /// The only budget the session reads: it charges every billed attempt here and stops,
    /// or waits, once the meter is exhausted.
    pub meter: Arc<SpendMeter>,
    /// The task a sidekick works on: grants scoped to it apply.
    pub task: Option<TaskId>,
    /// Bash children get this environment instead of the process's.
    pub parent_env: Option<BTreeMap<String, String>>,
    /// Caps each Bash call's timeout (Ruling 44).
    pub timeout_cap: Option<TimeoutCap>,
    /// Replaces the lead's system prompt.
    pub system: Option<Vec<SystemBlock>>,
    /// The blobs the session's ReadStored may read, shared with the supervisor (Ruling 69).
    pub stored: Option<Arc<StoredBlobs>>,
    /// The envelope nonces, shared with the supervisor (Ruling 59).
    pub nonces: Option<Arc<Nonces>>,
    /// What `on_demand` reads nested instruction files through; `None` for the real
    /// filesystem. A sidekick's reads the base commit's tree, never `work/` (Ruling 65).
    pub on_demand_fs: Option<Arc<dyn ReadFs + Send + Sync>>,
    /// The task's marker, installed in every Bash command of a sidekick (Ruling 73).
    pub task_mark: Option<Arc<TaskMark>>,
    /// Redacts tool results and runtime events before they are logged or sent (Ruling S10);
    /// `None` is `Scanner::empty()`, whose format rules still apply.
    pub scanner: Option<Arc<Scanner>>,
    /// Where the session shows what it does as it happens (Ruling T8); `None` sends nothing.
    pub live: Option<mpsc::UnboundedSender<LiveEvent>>,
    /// What a compaction re-injects after its summary (Ruling P11); `None` re-injects only
    /// the on-demand instructions placed so far.
    pub compactor: Option<Arc<dyn Compactor>>,
    /// Ends the turn in progress without ending the session (Ruling T6); `None` for a
    /// session nobody interrupts.
    pub interrupt: Option<Arc<TurnInterrupt>>,
}

#[derive(Debug)]
pub enum SessionError {
    Store(StoreError),
    Price(PriceError),
    /// The history was last sent to one destination, and this resume names another.
    DestinationMismatch {
        last: ModelRef,
        requested: ModelRef,
    },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => e.fmt(f),
            Self::Price(e) => e.fmt(f),
            Self::DestinationMismatch { last, requested } => write!(
                f,
                "this session was last on {last} and cannot resume on {requested}, which would \
                 send its history somewhere new. Pass `--model {last}` to resume it. In chat, \
                 `/model {requested}` then asks before it moves."
            ),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            Self::Price(e) => Some(e),
            Self::DestinationMismatch { .. } => None,
        }
    }
}

impl From<StoreError> for SessionError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<PriceError> for SessionError {
    fn from(e: PriceError) -> Self {
        Self::Price(e)
    }
}

/// A change of the session's model, asked for by a person.
#[derive(Clone)]
pub struct SwitchRequest {
    pub model: ModelRef,
    /// The client for the new model's provider, when it is not the one the session uses.
    ///
    /// The only source of a client is the builder launch hands the chat
    /// (`LeadProviders::build`), which is the function launch builds its own client with:
    /// it wraps the client in the launch's secret scanner and gives it the user's base URL,
    /// zero-retention setting and key. The session installs any client whose id is the
    /// model's provider, for a change inside the provider too, and cannot tell a scanned
    /// client from a bare one. One built anywhere else would send requests unscanned.
    pub provider: Option<Arc<dyn Provider>>,
    pub cache_intent: CacheIntent,
    /// The new model's compaction threshold, as launch computes one.
    pub compact_at: Option<u64>,
    /// Compact on the old model first when the history is too large for the new one.
    pub compact_first: bool,
    /// Compact on the old model first even when the history fits the new one.
    pub compact_always: bool,
    /// Written to the record as given.
    pub fusion: Option<String>,
    pub profile: Option<String>,
    pub estimate_usd: Option<Decimal>,
    /// A person answered the chat's warning for this change, with Enter or `c`. Written
    /// to the record as given. A change to another destination than the model in use
    /// when it would apply is dropped without it (`SwitchDrop::Unconfirmed`); one inside
    /// the destination applies either way.
    pub confirmed: bool,
}

impl SwitchRequest {
    pub fn new(model: ModelRef, cache_intent: CacheIntent, compact_at: Option<u64>) -> Self {
        Self {
            model,
            provider: None,
            cache_intent,
            compact_at,
            compact_first: false,
            compact_always: false,
            fusion: None,
            profile: None,
            estimate_usd: None,
            confirmed: false,
        }
    }
}

#[derive(Clone)]
struct PendingSwitch {
    request: SwitchRequest,
    price: ModelPrice,
    /// Only the older `set` interface retains the current threshold.
    keep_threshold: bool,
}

/// Where to resend the same history after an overflow, or after a plan stop
/// or non-retryable HTTP refusal at a new destination.
struct Undo {
    model: ModelRef,
    provider: Arc<dyn Provider>,
    price: ModelPrice,
    cache_intent: CacheIntent,
    compact_at: Option<u64>,
}

/// A handle for a UI that does not own the running session. A change within the same
/// destination applies at the next request (Ruling T11). A change to another destination
/// waits for the start of the next turn. A model with no price is refused, as
/// at launch. A change of provider must carry its client, and a change to another
/// destination must be `confirmed`, or the session drops it. The caller chooses the
/// intent as at launch. The session resolves the tier for the new model.
#[derive(Clone)]
pub struct ModelSwitch {
    prices: Arc<PriceTable>,
    next: Arc<Mutex<Option<Arc<PendingSwitch>>>>,
    size: Arc<AtomicU64>,
}

impl ModelSwitch {
    /// The most recent estimate of the session's history in prompt tokens.
    pub fn size(&self) -> u64 {
        self.size.load(Ordering::Relaxed)
    }

    /// Queue a change with the session's current threshold and no requested compaction.
    /// It is not confirmed, so it changes the model only inside the destination.
    pub fn set(&self, model: ModelRef, cache_intent: CacheIntent) -> Result<(), PriceError> {
        self.queue(SwitchRequest::new(model, cache_intent, None), true)
    }

    /// Replace the waiting change. An unpriced model leaves it untouched.
    pub fn request(&self, request: SwitchRequest) -> Result<(), PriceError> {
        self.queue(request, false)
    }

    fn queue(&self, request: SwitchRequest, keep_threshold: bool) -> Result<(), PriceError> {
        let price = self.prices.require_ref(&request.model)?.clone();
        *guard(&self.next) = Some(Arc::new(PendingSwitch {
            request,
            price,
            keep_threshold,
        }));
        Ok(())
    }

    /// Cancel a change that has yet to take effect.
    pub fn cancel(&self) -> bool {
        guard(&self.next).take().is_some()
    }

    /// The model requested for the next change, if any.
    pub fn waiting(&self) -> Option<ModelRef> {
        guard(&self.next)
            .as_ref()
            .map(|pending| pending.request.model.clone())
    }

    /// The price table models are priced from.
    pub fn prices(&self) -> &PriceTable {
        &self.prices
    }

    /// Keep the choice visible and cancellable through a summary. An interruption leaves
    /// it waiting. Even a replacement naming the same model is a different request.
    fn pending(&self) -> Option<Arc<PendingSwitch>> {
        guard(&self.next).clone()
    }

    fn finish(&self, pending: &Arc<PendingSwitch>) -> bool {
        guard(&self.next)
            .take_if(|current| Arc::ptr_eq(current, pending))
            .is_some()
    }
}

/// The effort of a session's next request, for a UI that does not own the running session.
/// A request takes it when it is built and keeps it through its retries. It is apart from
/// [`ModelSwitch`], so it neither replaces nor starts a change of the model that waits.
#[derive(Clone, Debug)]
pub struct EffortSwitch(Arc<Mutex<Effort>>);

impl EffortSwitch {
    pub fn new(effort: Effort) -> Self {
        Self(Arc::new(Mutex::new(effort)))
    }

    pub fn get(&self) -> Effort {
        *guard(&self.0)
    }

    pub fn set(&self, effort: Effort) {
        *guard(&self.0) = effort;
    }
}

/// Moves a running lead's requests at one provider to the key client for the
/// rest of this session. Only the person's answer at the plan limit does this.
#[derive(Clone, Default)]
pub struct AccessSwitch {
    key: Arc<Mutex<Option<Arc<dyn Provider>>>>,
    on_plan: Arc<AtomicBool>,
}

impl AccessSwitch {
    /// Keep the chosen client even while the lead is at another provider.
    pub fn to_key(&self, provider: Arc<dyn Provider>) {
        guard(&self.key).get_or_insert(provider);
    }

    /// Whether the lead's current provider reports plan access.
    pub fn on_plan(&self) -> bool {
        self.on_plan.load(Ordering::Relaxed)
    }

    fn over(&self, given: Arc<dyn Provider>) -> Arc<dyn Provider> {
        self.due(&given).unwrap_or(given)
    }

    fn due(&self, current: &Arc<dyn Provider>) -> Option<Arc<dyn Provider>> {
        let key = guard(&self.key).clone()?;
        (key.id() == current.id() && !Arc::ptr_eq(&key, current)).then_some(key)
    }
}

/// Chat already shows an initial plain prompt. A typed invocation or
/// a replacement after a refusal needs its own echo when it enters history.
enum FirstPrompt {
    Unchecked,
    Refused,
    Accepted(Option<String>),
}

/// A lead session. It holds the session's live lock until it and every tool context drop.
pub struct Session {
    reviews: Arc<crate::critic::Rounds>,
    /// The latest answer awaiting a lead check, independent of compaction.
    /// Its original turn has already been charged.
    held_answer: Option<(u64, String)>,
    /// What the current tool call did, for the log and a later resume.
    called: Option<Call>,
    /// The current command started with no critic, so nothing recorded it.
    unseen: bool,
    /// The critic when the request in progress began. Its answer is held for review,
    /// which reads the choice again.
    critic: Option<Arc<crate::critic::Client>>,
    rounds: u8,
    /// Whether the lead's tools offer the review actions.
    review_tool: bool,
    changes: Option<Tracker>,
    /// Waits here while there is no critic, for a choice made in chat.
    idle_changes: Option<Tracker>,
    skills: Option<SessionSkills>,
    task_role: Option<TaskRole>,
    provider: Arc<dyn Provider>,
    access: AccessSwitch,
    tools: ToolRegistry,
    policy: Policy,
    store: Arc<SessionStore>,
    price: ModelPrice,
    /// A model switch waiting for the next request or, to another destination, for the
    /// start of the next turn.
    switch: ModelSwitch,
    /// What the next request asks for. `cfg.effort` is only what the session started with.
    effort: EffortSwitch,
    trial: Option<Undo>,
    on_demand: Option<OnDemand>,
    fs: Arc<dyn ReadFs + Send + Sync>,
    groups: Arc<ProcessGroups>,
    clock: Arc<dyn Clock>,
    cwd: PathBuf,
    cfg: LeadConfig,
    lock: Arc<LiveLock>,
    ctx: ToolCtx,
    system: Vec<SystemBlock>,
    specs: Vec<ToolSpec>,
    prefix_len: usize,
    history: Vec<Message>,
    /// The destination of each reply, aligned with history through compaction and resume.
    origins: Vec<Option<Destination>>,
    /// The history's last user message carries text a person typed, which the messages
    /// do not say. Set as each user message joins the history; a run's prompt is the
    /// first to, so a resumed history needs none read from its log.
    spoke: bool,
    /// The next user message's blocks, sent before the next request.
    outbox: Vec<ContentBlock>,
    /// Instructions queued in `outbox` until that user message enters history.
    outbox_instructions: Vec<InstructionPlacement>,
    /// Inbox events for the next user message, after `outbox`. Logged as sent only when a
    /// request carries them; as undelivered if the run ends first.
    events: Vec<LeadEvent>,
    /// File and skill instructions to send after all results of this batch.
    pending_system: Vec<(String, InstructionPlacement)>,
    /// What the person's messages in `events` ran, to follow them into history.
    typed: Vec<(SkillPlacement, String)>,
    /// The start of the next request, once a command of its message, or of one refused
    /// before it, has run.
    early: Option<skill_shell::EarlyStart>,
    first_prompt: FirstPrompt,
    approver: Arc<dyn Approver>,
    overlay: Arc<PolicyOverlay>,
    inbox: Option<Arc<dyn Inbox>>,
    meter: Arc<SpendMeter>,
    task: Option<TaskId>,
    stored: Arc<StoredBlobs>,
    scanner: Arc<Scanner>,
    live: Option<mpsc::UnboundedSender<LiveEvent>>,
    interrupt: Option<Arc<TurnInterrupt>>,
    /// The current turn's signal: a child of the run's cancel token that `interrupt` also
    /// fires. Tools run under it.
    turn: CancellationToken,
    /// Every billed attempt of this session so far, failed ones included, in USD.
    spend: Decimal,
    /// Model turns that completed.
    turns: u32,
    /// Whether `run` has been called.
    ran: bool,
    compactor: Option<Arc<dyn Compactor>>,
    context: Option<ContextReading>,
    /// The prompt tokens of the last ordinary turn, which compaction resets.
    prompt_tokens: u64,
    /// How many messages the last ordinary request that succeeded carried: what an overflow
    /// summarizes, known to fit. Zero after a compaction.
    last_ok: usize,
    /// Whether this session was resumed and no request of its own has succeeded yet. Its
    /// prefix is rebuilt and may be larger than the one the last reported prompt covered.
    prefix_unmeasured: bool,
    /// A persistent failure disables threshold compaction for this session.
    /// A summary that overflows can still succeed after recovery.
    compact_failed: bool,
    background: Background,
    /// Whether an overflow compacted since the last ordinary turn succeeded. An interrupted
    /// attempt does not count.
    overflowed: bool,
    /// Each on-demand instruction body and its history index, kept across compactions
    /// since `OnDemand` will not load the files again.
    placed: Vec<(usize, String)>,
    skill_history: SkillHistory,
}

impl Session {
    /// A resume sends the history only where its last lead sent it. Moving it takes
    /// `/model`, which asks first.
    /// Launch also checks this before reconciliation or delegation can write to the log.
    pub fn check_resume_destination(
        last: &ModelRef,
        requested: &ModelRef,
    ) -> Result<(), SessionError> {
        if Destination::of(last) != Destination::of(requested) {
            return Err(SessionError::DestinationMismatch {
                last: last.clone(),
                requested: requested.clone(),
            });
        }
        Ok(())
    }

    /// Logs `SessionStarted` in `deps.session`, or in a session it creates in the store when
    /// that is `None`. Errors before writing anything if the model has no price.
    pub fn new(deps: SessionDeps, cfg: LeadConfig) -> Result<Self, SessionError> {
        Self::open(deps, cfg, None)
    }

    /// Continues the session `deps.session` holds, which [`CreatedSession::reopen`] opened:
    /// its history is rebuilt from its log as [`crate::rebuild_requests`] replays it, a
    /// compaction and an interrupted turn included, and `SessionResumed` is logged in place
    /// of `SessionStarted`. Its next prompt goes after that history, with no environment
    /// block. Its turns and spend so far count, but its meter starts from what `deps` gives.
    ///
    /// If the log ends with a turn whose tool calls nothing answered (the session stopped
    /// mid-tool), the answering message is appended first: each call's logged result where
    /// there is one, otherwise an error saying the session stopped before the call finished.
    /// No call is run again. Errors before writing anything if the model has no price or the
    /// log does not replay.
    pub fn resume(mut deps: SessionDeps, cfg: LeadConfig) -> Result<Self, SessionError> {
        let Some(created) = &deps.session else {
            return Err(SessionError::Store(StoreError::Corrupt(
                "only a reopened session can be resumed".into(),
            )));
        };
        let replay = Replay::resume(
            &deps.store,
            created.id(),
            &deps.prices,
            deps.stored.get_or_insert_with(Default::default),
        )?;
        // A supervisor has already logged this resume, after launch made the same check.
        let last = replay.lead.as_ref().unwrap_or(&created.meta().model);
        Self::check_resume_destination(last, &cfg.model)?;
        Self::open(deps, cfg, Some(replay))
    }

    fn open(
        deps: SessionDeps,
        mut cfg: LeadConfig,
        resumed: Option<Replay>,
    ) -> Result<Self, SessionError> {
        let price = deps.prices.require_ref(&cfg.model)?.clone();
        // The caller builds a lead's own meter with the budget as its limit (I30).
        if cfg.role == AgentRole::Lead && deps.meter.parent().is_none() {
            debug_assert_eq!(
                cfg.budget_usd,
                deps.meter.limit(),
                "the lead's meter limit must be its budget"
            );
        }
        let CreatedSession {
            meta,
            lock,
            skills: catalog,
            task_skills,
            task_role,
            snapshots,
            choices,
            rounds,
            reviews,
            ..
        } = match deps.session {
            Some(created) => created,
            None => CreatedSession::lead(
                &deps.store,
                cfg.meta(
                    &deps.cwd,
                    &deps.project_root,
                    deps.policy.unattended,
                    deps.clock.utc_now(),
                    cfg.role,
                    None,
                ),
            )?,
        };
        if let Some(limit) = task_role.as_ref().and_then(|r| r.max_turns) {
            cfg.max_turns = Some(cfg.max_turns.unwrap_or(limit).min(limit));
        }
        let stored = deps.stored.unwrap_or_default();
        let mut ctx = ToolCtx::new(
            deps.project_root.clone(),
            deps.policy.home.clone(),
            deps.policy.fusor_dir.clone(),
            deps.store.clone(),
            lock.clone(),
            CancellationToken::new(),
        )
        .with_registry(&deps.tools)
        .with_groups(deps.groups.clone())
        .with_cap_chars(cfg.cap_chars)
        .with_stored(stored.clone());
        let nonces = deps.nonces.unwrap_or_default();
        ctx = ctx.with_nonces(nonces.clone());
        if let Some(env) = deps.parent_env {
            ctx = ctx.with_parent_env(env);
        }
        if let Some(cap) = deps.timeout_cap {
            ctx = ctx.with_timeout_cap(cap);
        }
        if let Some(mark) = deps.task_mark {
            ctx = ctx.with_task_mark(mark);
        }
        let scanner = deps.scanner.unwrap_or_else(|| Arc::new(Scanner::empty()));
        // Bash's spill is redacted as it is written, before the session sees the result
        // (Ruling S10).
        ctx = ctx.with_scanner(scanner.clone());
        // Glob and Grep skip what the policy's `.fusorignore` matcher lists (Ruling S13).
        if let Some(m) = deps.overlay.ignored() {
            ctx = ctx.with_ignored(m);
        }
        *guard(&ctx.cwd) = deps.cwd.clone();
        let tier = cfg.cache_tier();
        let start = match &resumed {
            Some(_) => LogEvent::SessionResumed {
                model: cfg.model.clone(),
                fusor_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            // Delegation can fall back after creating the lead. Keep meta.json and
            // SessionStarted on the tier the requests will use.
            None if meta.cache_intent != cfg.cache_intent || meta.cache_tier != tier => {
                LogEvent::SessionStarted {
                    meta: deps
                        .store
                        .set_initial_cache(&lock, cfg.cache_intent, tier)?,
                }
            }
            None => LogEvent::SessionStarted { meta },
        };
        // `vars()` panics on an entry that is not UTF-8; such entries are skipped, as
        // at launch.
        let fs = deps.on_demand_fs.unwrap_or_else(|| {
            Arc::new(StdFs::new(
                &std::env::vars_os()
                    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                    .collect(),
            ))
        });
        let window = price.context_window;
        let skills = if let Some(task) = task_skills {
            SessionSkills::for_task(task, &scanner, window, &deps.store, nonces.clone())
        } else if let Some(catalog) = catalog.filter(|_| cfg.role == AgentRole::Lead) {
            if let Some(had) = resumed.as_ref().and_then(|r| r.skills_in_briefs) {
                catalog.keep_in_briefs(had);
            }
            let counts =
                if let Some(snapshot) = resumed.as_ref().and_then(|r| r.skill_catalog.as_ref()) {
                    let bytes = deps.store.get_blob(lock.id(), snapshot, None)?;
                    Some(skills::restore(
                        &mut catalog.catalog(),
                        fs.as_ref(),
                        &bytes,
                    )?)
                } else {
                    None
                };
            Some(SessionSkills::new(
                catalog,
                fs.clone(),
                &scanner,
                window,
                &deps.store,
                nonces.clone(),
                counts,
            ))
        } else if resumed.as_ref().is_some_and(|r| r.skill_catalog.is_some()) {
            return Err(
                StoreError::Corrupt("resume requires a fresh skill trust decision".into()).into(),
            );
        } else {
            None
        };
        let (resumed, mut replay) = (resumed.is_some(), resumed.unwrap_or_default());
        let (interrupted, critic) = {
            let mut book = guard(&reviews);
            if !resumed || book.preloaded_start().is_none() {
                deps.store.append(&lock, &start)?;
            }
            let interrupted = if resumed {
                book.resume(std::mem::take(&mut replay.reviews), &deps.store, &lock)?
            } else {
                Vec::new()
            };
            for event in choices {
                deps.store.append(&lock, &event)?;
            }
            book.lead = Some(cfg.model.clone());
            (interrupted, book.client.clone())
        };
        let unanswered = replay.unanswered();
        let mut system = deps
            .system
            .unwrap_or_else(|| lead_system_prompt(&deps.instructions, cfg.delegation));
        let mut specs = deps.tools.specs();
        if critic.is_some() {
            if let Some(tool) = specs.iter_mut().find(|s| s.name == "TaskReview") {
                crate::prompt::extend_review_tool(tool, rounds);
            } else {
                specs.push(crate::prompt::review_tool(rounds));
            }
        }
        if let Some(skills) = &skills {
            skills.append_prefix(&mut system, &mut specs);
        }
        if resumed {
            replay.restore_skill_prefix(&mut system);
        }
        let capture = snapshots
            .as_ref()
            .is_some_and(|(_, _, selected)| *selected || critic.is_some());
        let tracker = snapshots
            .filter(|_| cfg.role == AgentRole::Lead)
            .map(|(paths, trust, _)| {
                Tracker::new(
                    paths,
                    trust,
                    lock.id().to_string(),
                    scanner.clone(),
                    // A critic chosen later starts afresh.
                    replay.active.filter(|_| capture),
                )
            });
        let (changes, idle_changes) = if capture {
            (tracker, None)
        } else {
            (None, tracker)
        };
        let mut session = Self {
            held_answer: None,
            called: None,
            unseen: false,
            reviews: Arc::new(crate::critic::Rounds::new(
                deps.store.clone(),
                lock.clone(),
                reviews,
                cfg.role,
                nonces,
                interrupted,
            )),
            review_tool: critic.is_some(),
            critic,
            rounds,
            changes,
            idle_changes,
            skills,
            task_role,
            prefix_len: size::prefix_len(&system, &specs),
            system,
            specs,
            access: AccessSwitch {
                on_plan: Arc::new(AtomicBool::new(deps.provider.access() == Access::Plan)),
                ..AccessSwitch::default()
            },
            provider: deps.provider,
            tools: deps.tools,
            policy: deps.policy,
            store: deps.store,
            price,
            switch: ModelSwitch {
                prices: Arc::new(deps.prices),
                next: Arc::default(),
                size: Arc::default(),
            },
            effort: EffortSwitch::new(cfg.effort),
            trial: None,
            on_demand: deps.on_demand,
            fs,
            groups: deps.groups,
            clock: deps.clock,
            cwd: deps.cwd,
            cfg,
            lock,
            ctx,
            history: std::mem::take(&mut replay.history),
            origins: replay.origins,
            spoke: false,
            outbox: Vec::new(),
            outbox_instructions: Vec::new(),
            events: Vec::new(),
            pending_system: Vec::new(),
            typed: Vec::new(),
            early: None,
            first_prompt: FirstPrompt::Unchecked,
            approver: deps.approver,
            overlay: deps.overlay,
            inbox: deps.inbox,
            meter: deps.meter,
            task: deps.task,
            stored,
            scanner,
            live: deps.live,
            interrupt: deps.interrupt,
            turn: CancellationToken::new(),
            spend: replay.spend,
            turns: replay.turns,
            ran: false,
            compactor: deps.compactor,
            context: None,
            prompt_tokens: replay.prompt_tokens,
            last_ok: replay.last_ok,
            prefix_unmeasured: resumed,
            compact_failed: false,
            background: Background::new(replay.attempted),
            overflowed: false,
            placed: replay.placed,
            skill_history: replay.skill_history,
        };
        if let Some(loader) = &mut session.on_demand {
            for path in replay.loaded_paths {
                loader.mark_loaded(&path, session.fs.as_ref());
            }
        }
        if let Some(skills) = &mut session.skills {
            session.skill_history.charge_changes(&mut skills.index);
            let listing = session.system.iter().map(|b| b.text.as_str());
            let listing = listing.filter(|t| t.starts_with(crate::skill_index::LAUNCH_TAG));
            skills.publish(listing.chain(session.skill_history.changes()));
        }
        // A session that stopped mid-tool: every call is answered, none run again.
        if !unanswered.is_empty() || !replay.pending_activations.is_empty() {
            for blob in replay.pending_activations {
                session.recover_skill_activation(&blob)?;
            }
            let content = unanswered
                .into_iter()
                .map(|id| {
                    let (content, is_error) = replay.results.remove(&id).unwrap_or_else(|| {
                        (
                            "interrupted: the session stopped before this call finished".into(),
                            true,
                        )
                    });
                    ContentBlock::ToolResult {
                        tool_use_id: id,
                        content,
                        is_error,
                        extra: Map::new(),
                    }
                })
                .collect();
            // A crash can also occur after the results have reached history
            // but before their separate system message. Flush only what is missing.
            session.push_answers(content, &[])?;
        }
        session.publish_size();
        if resumed {
            session.estimate_context();
        }
        Ok(session)
    }

    /// The last successful input plus everything added since, including its answer.
    fn prompt_with_growth(&self) -> u64 {
        let bytes = size::message_bytes(&self.history[self.last_ok..]);
        self.prompt_tokens.saturating_add(size::tokens(bytes))
    }

    /// The last reported prompt covers everything before `last_ok`, including the prefix.
    /// After a resume that prefix may have grown, so until a request of this session's own
    /// succeeds the size is at least the estimate of the whole request.
    fn history_size(&self) -> u64 {
        let whole = || size::tokens(self.prefix_len + size::message_bytes(&self.history));
        if self.last_ok == 0 {
            whole()
        } else if self.prefix_unmeasured {
            self.prompt_with_growth().max(whole())
        } else {
            self.prompt_with_growth()
        }
    }

    fn publish_size(&self) {
        self.switch
            .size
            .store(self.history_size(), Ordering::Relaxed);
    }

    /// The initial display is empty on a fresh session and estimated after resume repair.
    pub fn context(&self) -> Option<ContextReading> {
        self.context
    }

    /// Whether this session has ever received an ordinary answer, including before resume.
    pub fn has_answered(&self) -> bool {
        self.turns > 0
    }

    fn set_context(&mut self, reading: ContextReading) {
        self.context = Some(reading);
        self.show(LiveEvent::Context(reading));
    }

    fn estimate_context(&mut self) {
        // Every history change publishes history_size() to the picker.
        self.set_context(ContextReading {
            tokens: self.switch.size(),
            estimated: true,
        });
    }

    /// What on-demand instruction loading skipped or could not read since the last call;
    /// empty when on-demand loading is off.
    pub fn take_on_demand_report(&mut self) -> ParseReport {
        self.on_demand
            .as_mut()
            .map(OnDemand::take_report)
            .unwrap_or_default()
    }

    pub fn id(&self) -> &SessionId {
        self.lock.id()
    }

    /// The session's live lock, such as the parent lock a child session is created under.
    pub fn lock(&self) -> &Arc<LiveLock> {
        &self.lock
    }

    /// The blobs this session's ReadStored may read; the supervisor registers labelled blobs
    /// here (Ruling 69).
    pub fn stored(&self) -> &Arc<StoredBlobs> {
        &self.stored
    }

    /// Queue a model and cache intent through [`ModelSwitch`], keeping the session's threshold.
    /// A model with no price is refused and changes nothing (Ruling T11). A model at
    /// another destination is dropped when it would apply: only a confirmed request moves
    /// the conversation.
    pub fn set_model(
        &mut self,
        model: ModelRef,
        cache_intent: CacheIntent,
    ) -> Result<(), PriceError> {
        self.switch.set(model, cache_intent)
    }

    /// A handle for changing this session's model while it runs.
    pub fn model_switch(&self) -> ModelSwitch {
        self.switch.clone()
    }

    /// A handle for changing this session's effort while it runs.
    pub fn effort_switch(&self) -> EffortSwitch {
        self.effort.clone()
    }

    /// A handle for moving this session to the key while it runs.
    pub fn access_switch(&self) -> AccessSwitch {
        self.access.clone()
    }

    /// A handle for changing this session's critic while it runs.
    pub fn critic_switch(&self) -> crate::critic::CriticSwitch {
        crate::critic::CriticSwitch(self.reviews.clone())
    }

    /// Reads the directory the tools resolve relative paths against while the session runs.
    pub fn tool_cwd(&self) -> Arc<dyn Fn() -> PathBuf + Send + Sync> {
        let cwd = self.ctx.cwd.clone();
        Arc::new(move || guard(&cwd).clone())
    }

    fn at_turn_start(&self) -> bool {
        at_turn_start(&self.history, self.spoke)
    }

    /// Revisit the same flushed boundary if a choice arrived while we
    /// waited for stale work. Do not take inbox events or run tools again.
    async fn before_request(&mut self, resent: bool) -> Result<ControlFlow<()>, StoreError> {
        loop {
            self.apply_pending_key();
            let ControlFlow::Continue(requested) = self.switch_before_request(resent).await? else {
                return Ok(ControlFlow::Break(()));
            };
            // Even a failed required join was this boundary's attempt.
            if !resent && !requested {
                match self.automatic().await? {
                    Compacted::Interrupted => return Ok(ControlFlow::Break(())),
                    Compacted::Reconsider => continue,
                    _ => {}
                }
            }
            return Ok(ControlFlow::Continue(()));
        }
    }

    /// Check the flushed history before changing the model that will see it. Break off
    /// building the request if the turn is interrupted during a requested compaction.
    ///
    /// Recheck a choice replaced during its summary before sending this request. Leave
    /// a change to another destination waiting until the start of the next turn.
    async fn switch_before_request(
        &mut self,
        resent: bool,
    ) -> Result<ControlFlow<(), bool>, StoreError> {
        let mut requested = false;
        let mut installed = false;
        while let Some(pending) = self.switch.pending() {
            let request = &pending.request;
            if request.model == self.cfg.model {
                self.switch.finish(&pending);
                continue;
            }
            let crosses = Destination::of(&request.model) != Destination::of(&self.cfg.model);
            // Consent to a new destination is the person's answer to the chat's warning,
            // which the request carries as `confirmed`. The chat asks by comparing with
            // the model it shows. The model in use here may be another by now: an undo
            // went back while a change chosen inside the refused destination waited.
            // Such a change is dropped, never applied, and the person chooses again.
            if crosses && !request.confirmed {
                if self.switch.finish(&pending) {
                    self.show(LiveEvent::ModelSwitchDropped {
                        to: request.model.clone(),
                        kept: self.cfg.model.clone(),
                        size: self.history_size(),
                        limit: 0,
                        why: SwitchDrop::Unconfirmed,
                    });
                }
                continue;
            }
            if crosses && !self.at_turn_start() {
                break;
            }
            // A choice made while the UI was one event behind may lack the right client.
            let provider = request
                .provider
                .as_ref()
                .map_or(self.cfg.model.provider, |p| p.id());
            if provider != request.model.provider {
                if self.switch.finish(&pending) {
                    self.show(LiveEvent::ModelSwitchDropped {
                        to: request.model.clone(),
                        kept: self.cfg.model.clone(),
                        size: self.history_size(),
                        limit: 0,
                        why: SwitchDrop::NoProvider,
                    });
                }
                continue;
            }
            let compact_at = if pending.keep_threshold {
                self.cfg.compact_at
            } else {
                request.compact_at
            };
            let limit = compact_at.or(pending.price.context_window);
            let mut size = self.history_size();
            let mut why = SwitchDrop::TooLarge;
            if !installed
                && (request.compact_always
                    || (request.compact_first && limit.is_some_and(|limit| size >= limit)))
            {
                // A resend continues the history as it stands, so the summary and the
                // change wait for the next ordinary request.
                if resent {
                    break;
                }
                let (outcome, used_job) =
                    self.compact(Boundary::Requested(&pending, limit)).await?;
                match outcome {
                    Compacted::Reconsider => continue,
                    Compacted::Interrupted => return Ok(ControlFlow::Break(())),
                    Compacted::Rejected
                    | Compacted::Discarded
                    | Compacted::Transient
                    | Compacted::PlanStopped(_) => {
                        why = SwitchDrop::CompactionFailed;
                    }
                    Compacted::Accepted => {
                        installed = true;
                        size = self.history_size();
                        why = SwitchDrop::StillTooLarge;
                    }
                }
                // A failed serial request still gets the usual threshold check.
                requested |= used_job;
            }
            let rejected = why == SwitchDrop::CompactionFailed;
            // False if the choice was cancelled or replaced during its summary. An
            // accepted summary stands either way.
            let ours = self.switch.finish(&pending);
            // A rejected summary is reported against the choice it was for when another
            // took its place. A cancelled choice has nothing left to report.
            let report = ours || (rejected && self.switch.pending().is_some());
            if report && (rejected || limit.is_some_and(|limit| size >= limit)) {
                self.show(LiveEvent::ModelSwitchDropped {
                    to: request.model.clone(),
                    kept: self.cfg.model.clone(),
                    size,
                    limit: limit.unwrap_or(0),
                    why,
                });
                continue;
            }
            // Only a request this pass took out of the slot, whose history fits, applies.
            if !ours || rejected {
                continue;
            }

            let PendingSwitch {
                mut request, price, ..
            } = Arc::unwrap_or_clone(pending);
            request.compact_at = compact_at;
            self.switch_model(request, price, size, None)?;
        }
        Ok(ControlFlow::Continue(requested))
    }

    /// Every client change passes here so neither a queued choice nor an undo
    /// can put this provider back on the plan after the person chose the key.
    fn set_provider(&mut self, given: Arc<dyn Provider>) {
        self.provider = self.access.over(given);
        self.background.destination += 1;
        self.access
            .on_plan
            .store(self.provider.access() == Access::Plan, Ordering::Relaxed);
    }

    /// A summary and an ordinary request can run in the same pass. Check
    /// before each send, keeping one client for the whole retry group.
    fn apply_pending_key(&mut self) {
        if let Some(key) = self.access.due(&self.provider) {
            self.set_provider(key);
        }
    }

    /// Install the client for a change or an undo, retaining the previous one for the trial.
    fn switch_provider(&mut self, provider: Option<Arc<dyn Provider>>) -> Arc<dyn Provider> {
        let previous = self.provider.clone();
        if let Some(client) = provider {
            self.set_provider(client);
        }
        previous
    }

    /// Applying a change and undoing one both update the same settings and write a record.
    fn switch_model(
        &mut self,
        request: SwitchRequest,
        price: ModelPrice,
        size: u64,
        undone: Option<ErrorClass>,
    ) -> Result<(), StoreError> {
        let from = std::mem::replace(&mut self.cfg.model, request.model);
        let conflict = self.reviews.set_lead(&self.cfg.model)?;
        self.background.destination += 1;
        let old_provider = self.switch_provider(request.provider);
        self.discard_stale()?;
        let old_price = std::mem::replace(&mut self.price, price);
        // Keep the first undo target across interrupted trials until we land back on it.
        if self
            .trial
            .as_ref()
            .is_some_and(|undo| undo.model == self.cfg.model)
        {
            self.trial = None;
        } else if undone.is_none() && self.trial.is_none() {
            self.trial = Some(Undo {
                model: from.clone(),
                provider: old_provider,
                price: old_price,
                cache_intent: self.cfg.cache_intent,
                compact_at: self.cfg.compact_at,
            });
        }
        self.cfg.cache_intent = request.cache_intent;
        self.cfg.compact_at = request.compact_at;
        self.log(&LogEvent::ModelSwitch {
            role: AgentRole::Lead,
            from: Some(from.clone()),
            to: self.cfg.model.clone(),
            fusion: request.fusion,
            profile: request.profile,
            prompt_tokens: size,
            estimate_usd: request.estimate_usd,
            confirmed: request.confirmed,
        })?;
        self.show(LiveEvent::ModelSwitched {
            from,
            to: self.cfg.model.clone(),
            undone,
        });
        if let Some(critic) = conflict {
            self.show(LiveEvent::CriticCleared {
                critic,
                lead: self.cfg.model.clone(),
            });
        }
        Ok(())
    }

    /// This session's own spend so far in USD: the sum of every billed attempt's cost. Its
    /// meter may also count spend charged below it.
    pub fn spend_usd(&self) -> Decimal {
        self.spend + self.reviews.spent()
    }

    /// Runs `prompt` until the model ends its turn or a limit, error or `cancel` stops it.
    /// With an inbox, an end of turn, a successful final-tool call, an exhausted meter or a
    /// passed deadline waits on it instead, and its events continue the run. Every exit kills
    /// the session's remaining commands and logs `SessionEnded`.
    ///
    /// A session runs once: a second call returns `Failed { class: Invalid }` without
    /// sending a request or logging anything.
    pub async fn run(&mut self, prompt: String, cancel: CancellationToken) -> TurnOutcome {
        self.run_with_fallback(prompt, cancel).await.0
    }

    /// Like [`Session::run`], also returning any earlier answer released
    /// because the lead stopped while checking a review. The outcome and
    /// the caller's exit status still describe how the lead stopped.
    pub async fn run_with_fallback(
        &mut self,
        prompt: String,
        cancel: CancellationToken,
    ) -> (TurnOutcome, Option<String>) {
        if self.ran {
            return (
                TurnOutcome::Failed {
                    class: ErrorClass::Invalid,
                },
                None,
            );
        }
        self.ran = true;
        // A dropped run must also stop a detached worker. The session itself
        // may outlive this future. Never cancel the caller's token on failure.
        let run = cancel.child_token();
        let _guard = run.clone().drop_guard();
        self.background.run = run.clone();
        self.arm(&run);
        let result = self.drive(prompt, &run).await;
        self.early = None;
        self.release_request().await;
        let cleanup = self.stop_compaction().await;
        let mut outcome = match cleanup.and(result) {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(error = %e, "writing the session log failed; ending the session");
                TurnOutcome::Failed {
                    class: ErrorClass::Invalid,
                }
            }
        };
        // Answers not yet sent are still logged, so history stays whole; events no request
        // carried are logged as undelivered.
        if !matches!(outcome, TurnOutcome::Failed { .. })
            && let Err(e) = self.settle()
        {
            tracing::error!(error = %e, "writing the session log failed; ending the session");
            outcome = TurnOutcome::Failed {
                class: ErrorClass::Invalid,
            };
        }
        let fallback = if matches!(outcome, TurnOutcome::Completed { .. }) {
            None
        } else {
            self.release_held_answer()
        };
        if outcome == TurnOutcome::Interrupted {
            self.estimate_context();
        }
        let groups = self.groups.clone();
        // Closed, not only emptied: a command still being spawned is killed when it registers
        // (Ruling S32).
        let _ = tokio::task::spawn_blocking(move || groups.close()).await;
        let ended = LogEvent::SessionEnded {
            outcome: SessionOutcome::from(&outcome),
        };
        if let Err(e) = self.store.append(&self.lock, &ended) {
            tracing::error!(error = %e, "logging the end of the session failed");
        }
        (outcome, fallback)
    }

    pub fn reviews(&self) -> &crate::critic::Rounds {
        &self.reviews
    }

    /// Only call with the current, freshly permission-checked review input.
    pub fn deliver_review(
        &mut self,
        work: fusor_protocol::critic::Work,
        prepared: &crate::critic::Prepared,
    ) -> Result<bool, StoreError> {
        self.reviews.clone().deliver(work, prepared, |id, body| {
            self.push_history_with_review(
                Message {
                    role: Role::User,
                    content: vec![text(body)],
                },
                &[],
                vec![],
                Some(id),
            )
            .map(|_| ())
        })
    }

    /// Prepare local evidence on a blocking thread while the request and
    /// answer are pinned. Inactive for sessions without a selected critic.
    pub fn on_proposal(&mut self, prepare: impl Fn(changes::Proposal<'_>) + Send + Sync + 'static) {
        if let Some(changes) = &mut self.changes {
            changes.prepare(Arc::new(prepare));
        }
    }

    fn show_fallback(&self, notice: &'static str) {
        self.show(if notice == changes::FALLBACK {
            LiveEvent::SnapshotUnavailable
        } else {
            LiveEvent::CriticNotice(notice.into())
        });
    }

    /// Take up a choice made in chat, before this request's starting point is captured.
    /// One made later waits for the next request, so a review never misses earlier work.
    fn adopt_critic(&mut self) {
        let chosen = self
            .reviews
            .client()
            .filter(|_| self.reviews.disabled().is_none());
        if chosen.is_some() {
            if self.changes.is_none() {
                self.changes = self.idle_changes.take();
            }
            self.offer_review_tool();
        } else if self.critic.is_some() {
            self.idle_changes = self.changes.take();
            if let Some(changes) = &mut self.idle_changes {
                changes.forget_recovery();
            }
        }
        self.reviews
            .cover_request(chosen.is_some() && self.changes.is_some());
        self.critic = chosen;
    }

    /// A takeover's review can use a critic chosen during this request, so its commands
    /// are recorded from then on.
    fn reviewer(&self) -> Option<Arc<crate::critic::Client>> {
        self.critic.clone().or_else(|| self.reviews.client())
    }

    /// The tools stay as they are when the critic goes off, to keep the cached prefix.
    fn offer_review_tool(&mut self) {
        if std::mem::replace(&mut self.review_tool, true) {
            return;
        }
        let mut fresh = self.tools.specs();
        for spec in &mut self.specs {
            if let Some(i) = fresh.iter().position(|s| s.name == spec.name) {
                *spec = fresh.swap_remove(i);
            }
        }
        if let Some(tool) = self.specs.iter_mut().find(|s| s.name == "TaskReview") {
            crate::prompt::extend_review_tool(tool, self.rounds);
        } else {
            self.specs.push(crate::prompt::review_tool(self.rounds));
        }
        self.prefix_len = size::prefix_len(&self.system, &self.specs);
    }

    async fn begin_request(&mut self) -> Option<&'static str> {
        self.adopt_critic();
        match self.early.take() {
            Some(early) => early.notice.filter(|_| self.changes.is_some()),
            None => self.capture_start().await,
        }
    }

    async fn capture_start(&mut self) -> Option<&'static str> {
        if let Some(changes) = &mut self.changes
            && changes
                .start(
                    &mut self.ctx,
                    &self.store,
                    &self.lock,
                    self.inbox.as_deref(),
                    self.critic.as_ref().map(|c| c.deadline()),
                )
                .await
            && !self.turn.is_cancelled()
        {
            let notice = changes.fallback();
            self.show_fallback(notice);
            return Some(notice);
        }
        None
    }

    async fn release_request(&mut self) {
        // The start of the next request stays, whatever ends before that begins.
        if self.early.is_none()
            && let Some(changes) = &mut self.changes
        {
            changes.release(&mut self.ctx).await;
        }
        self.reviews.cover_request(false);
    }

    async fn drive(
        &mut self,
        prompt: String,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome, StoreError> {
        if !matches!(self.first_prompt, FirstPrompt::Accepted(_)) {
            self.check_prompt(&prompt).await;
        }
        let FirstPrompt::Accepted(echo) = &mut self.first_prompt else {
            return Ok(TurnOutcome::Failed {
                class: ErrorClass::Invalid,
            });
        };
        let echo = echo.take();
        let mut content = Vec::new();
        if self.history.is_empty() {
            content.push(text(env_facts(&self.cwd, self.clock.utc_now())));
        }
        content.push(text(prompt));
        // The prompt is the user's (or, for a sidekick, the lead's brief) and goes as given.
        let typed = [content.len() - 1];
        let mut placed = Vec::new();
        if let Some(mut file) = self.task_role.as_mut().and_then(|r| r.body.take()) {
            file.text = self.redact(file.text, false)?;
            file.path = self
                .scanner
                .redact(&file.path.to_string_lossy())
                .text
                .into();
            placed.push(InstructionPlacement {
                block: content.len(),
                paths: vec![file.path.clone()],
                skill: None,
            });
            content.push(text(instruction_text(&file)));
        }
        // Outside the prefix, so that it is the same for every task with a list.
        if let Some(listing) = self.skills.as_mut().and_then(|s| s.take_listing()) {
            placed.push(InstructionPlacement {
                block: content.len(),
                paths: Vec::new(),
                skill: Some(SkillPlacement::Changes),
            });
            content.push(text(listing));
        }
        if let Some(notice) = self.begin_request().await {
            content.push(text(notice.to_owned()));
        }
        let ts = self.push_history(
            Message {
                role: Role::User,
                content,
            },
            &typed,
            placed,
        )?;
        self.tell_changes();
        self.queue_typed();
        self.push_answers(Vec::new(), &[])?;
        if let Some(message) = echo {
            self.show(LiveEvent::HumanSent {
                ts,
                texts: vec![message],
            });
        }
        self.show_active();

        // Whether the next request resends a paused turn, which takes no new user message.
        let mut resend = false;
        loop {
            if cancel.is_cancelled() {
                return Ok(TurnOutcome::Interrupted);
            }
            // The person interrupted the turn: any unanswered calls already have their
            // results in the outbox, so history stays valid whatever comes next.
            if self.turn.is_cancelled() {
                match self
                    .pause(Pause::Interrupted, TurnOutcome::Interrupted, cancel)
                    .await
                {
                    Some(o) => return Ok(o),
                    None => {
                        resend = false;
                        continue;
                    }
                }
            }
            if self.cfg.max_turns.is_some_and(|max| self.turns >= max) {
                return Ok(TurnOutcome::MaxTurns);
            }
            if self.turns > 0
                && !resend
                && let Some(inbox) = self.inbox.clone()
            {
                let turn = self.turn.clone();
                let point = tokio::select! {
                    biased;
                    // A cancel ends the run and an interrupt pauses it, at the loop's top.
                    _ = turn.cancelled() => continue,
                    p = inbox.at_safe_point() => p,
                };
                let events = self.run_typed_events(point.events, None).await?;
                self.queue_events(events);
                if point.deadline
                    && let Some(o) = self
                        .pause(Pause::Deadline, TurnOutcome::Interrupted, cancel)
                        .await
                {
                    return Ok(o);
                }
            }
            if self.meter.exhausted() {
                match self
                    .pause(Pause::BudgetReached, TurnOutcome::BudgetReached, cancel)
                    .await
                {
                    Some(o) => return Ok(o),
                    None => {
                        // A raise alone preserves the resend. Typed input starts
                        // a fresh request, including its safe point and size check.
                        if self.events.iter().any(|event| event.human) {
                            resend = false;
                        }
                        continue;
                    }
                }
            }
            let resent = std::mem::take(&mut resend);
            self.flush()?;
            if self.context.is_some() {
                self.estimate_context();
            }
            if self.before_request(resent).await?.is_break() {
                continue;
            }

            if let Err(e) = attributed(self.history.len(), self.origins.len()) {
                tracing::error!(error = %e, "ending the session");
                return Ok(stopped_by(e.class));
            }
            let req = self.request(self.history.len());
            let started = self.clock.now();
            // Each failed attempt is logged and its billed usage charged here, once; the
            // error `with_retries` finally returns is one of them and is not charged again.
            // Retries stop once the meter is exhausted or a log write fails. The meter is read
            // again just before every attempt, after any backoff or retry-after wait, because
            // another session on a shared meter may spend while this one waits: no retry is
            // sent past an exhausted meter.
            let mut halted = None;
            let gated = AtomicBool::new(false);
            // Rate-limit waits so far, as `with_retries` counts them, so each wait it
            // will make is announced once.
            let mut waits = RateLimitWaits::default();
            // The last failed attempt's class, which the retry's boundary event carries.
            let failed: Mutex<Option<ErrorClass>> = Mutex::new(None);
            let turn = self.turn.clone();
            self.apply_pending_key();
            let source = self.source();
            let provider_id = self.provider.id();
            let access = self.provider.access();
            // A command may have changed files even when no write tool ran.
            // With a critic, the stop reason determines what is progress.
            let holding = self.critic.is_some();
            let sent = {
                let (store, lock, price, spend, meter, scanner, live) = (
                    &self.store,
                    &self.lock,
                    &self.price,
                    &mut self.spend,
                    &self.meter,
                    &self.scanner,
                    self.live.as_ref(),
                );
                let (retry, clock) = (&self.cfg.retry, self.clock.as_ref());
                let on_attempt = |e: &ProviderError, attempt: u32| {
                    // Not a provider error: the gate below refused to send.
                    if gated.load(Ordering::Relaxed) {
                        halted = Some(Halt::Budget);
                        return ControlFlow::Break(());
                    }
                    *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(e.class.clone());
                    let (_, billing) =
                        charge_attempt(access, price, e.usage.as_ref(), spend, meter);
                    let ev = LogEvent::ProviderError {
                        class: e.class.clone(),
                        attempt,
                        model: Some(self.cfg.model.clone()),
                        usage: e.usage,
                        message: Some(
                            scanner
                                .redact(&e.message)
                                .text
                                .chars()
                                .take(PROVIDER_MESSAGE_CHARS)
                                .collect(),
                        ),
                        billing,
                        compaction: None,
                    };
                    if let Err(err) = store.append(lock, &ev) {
                        halted = Some(Halt::Log(err));
                        return ControlFlow::Break(());
                    }
                    // A pause-class error is not retried anyway, and the user must see it
                    // rather than the budget.
                    let retries = matches!(
                        retry_action(&e.class),
                        RetryAction::Backoff | RetryAction::WaitFor(_)
                    );
                    if retries && meter.exhausted() {
                        halted = Some(Halt::Budget);
                        return ControlFlow::Break(());
                    }
                    if let ErrorClass::RateLimited { retry_after } = &e.class {
                        // A session that may not wait (a sidekick's) returns every rate
                        // limit at once, with or without a reset time: its supervisor
                        // waits instead (plan 3, Task 8).
                        if retry.max_wait.is_zero() {
                            return ControlFlow::Break(());
                        }
                        // The wait `with_retries` makes, as it decides it.
                        if let Some(d) = waits.next(retry, *retry_after) {
                            let until =
                                timestamp::from_std(d).and_then(|d| clock.utc_now().checked_add(d));
                            if let (Some(live), Some(until)) = (live, until) {
                                let _ = live.send(LiveEvent::RateLimitWait {
                                    provider: provider_id,
                                    until,
                                });
                            }
                        }
                    }
                    ControlFlow::Continue(())
                };
                let provider = self.provider.as_ref();
                let req = &req;
                let gated = &gated;
                let failed = &failed;
                let mut attempts = 0u32;
                let send = with_retries(&self.cfg.retry, self.clock.as_ref(), on_attempt, || {
                    let stop = meter.exhausted() || turn.is_cancelled();
                    gated.store(stop, Ordering::Relaxed);
                    attempts += 1;
                    if attempts > 1
                        && !stop
                        && let Some(live) = live
                    {
                        let class = failed
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone()
                            .unwrap_or(ErrorClass::Dropped);
                        let _ = live.send(LiveEvent::Retrying(class));
                    }
                    async move {
                        if stop {
                            return Err(ProviderError {
                                class: ErrorClass::Invalid,
                                status: None,
                                message: "the spend meter is exhausted; not sent".into(),
                                usage: None,
                            });
                        }
                        stream_turn(provider, req, live.filter(|_| !holding)).await
                    }
                });
                // A cancel mid-stream drops the attempt, and with it the usage billed so far:
                // the provider reports usage only when a stream ends or fails. Fixed when it
                // exposes running usage.
                tokio::select! {
                    biased;
                    _ = turn.cancelled() => None,
                    r = send => Some(r),
                }
            };
            // A cancel ends the run and an interrupt pauses it, at the loop's top; the
            // interrupted answer is not history.
            let Some(sent) = sent else {
                continue;
            };
            if matches!(&sent, Err(e) if matches!(e.class, ErrorClass::SignInEnded | ErrorClass::PlanLimit))
            {
                self.background.destination += 1;
                self.discard_stale()?;
            }
            let (stop, usage, mut message) = match (sent, halted) {
                (Ok(t), None) => t,
                (Ok((_, usage, _)), Some(Halt::Log(e))) => {
                    // Unreachable while a log failure breaks the retries, but a paid
                    // response is charged before the error ends the run.
                    self.charge(access, Some(&usage));
                    return Err(e);
                }
                (_, Some(Halt::Log(e))) => return Err(e),
                (Ok(t), Some(Halt::Budget)) => t,
                // The budget check above stops the run, or waits for a raise.
                (Err(_), Some(Halt::Budget)) => {
                    resend = resent;
                    continue;
                }
                // Let the supervisor release the slot while we keep the child session
                // and the exact history of the failed request.
                (Err(e), None)
                    if self.cfg.role == AgentRole::Sidekick
                        && let ErrorClass::RateLimited { retry_after } = e.class =>
                {
                    let why = Pause::RateLimited { retry_after };
                    if let Some(o) = self.pause(why, stopped_by(e.class), cancel).await {
                        return Ok(o);
                    }
                    resend = true;
                    continue;
                }
                // Resend on the model that last answered. A plan stop can arrive
                // during refresh or streaming without an HTTP status.
                (Err(e), None)
                    if let Some(undo) = self.trial.take_if(|undo| {
                        let crossed =
                            Destination::of(&undo.model) != Destination::of(&self.cfg.model);
                        let plan_stop =
                            matches!(e.class, ErrorClass::PlanLimit | ErrorClass::SignInEnded);
                        e.class == ErrorClass::ContextOverflow
                            || (crossed && (plan_stop || strands(&e)))
                    }) =>
                {
                    // The refused request's profile named the other model.
                    let request = SwitchRequest {
                        provider: Some(undo.provider),
                        ..SwitchRequest::new(undo.model, undo.cache_intent, undo.compact_at)
                    };
                    self.switch_model(request, undo.price, self.history_size(), Some(e.class))?;
                    resend = true;
                    continue;
                }
                // A lead's overflow compacts what the last request that succeeded carried,
                // once a step, and sends again. Sidekicks do not compact yet.
                (Err(e), None)
                    if e.class == ErrorClass::ContextOverflow
                        && self.cfg.role == AgentRole::Lead
                        && !self.overflowed
                        && self.last_ok > 0 =>
                {
                    self.overflowed = true;
                    let (outcome, _) = self.compact(Boundary::Overflow).await?;
                    match outcome {
                        Compacted::Accepted => {
                            resend = true;
                            continue;
                        }
                        Compacted::Rejected
                        | Compacted::Discarded
                        | Compacted::Transient
                        | Compacted::Reconsider => {
                            return Ok(stopped_by(e.class));
                        }
                        // The summary never ran. The next overflow gets its own attempt.
                        Compacted::PlanStopped(class) => {
                            self.overflowed = false;
                            if let Some(o) = self.plan_stop(class, cancel).await {
                                return Ok(o);
                            }
                            resend = true;
                            continue;
                        }
                        // Ended or paused at the loop's top. The attempt never finished, so
                        // the next overflow gets its own.
                        Compacted::Interrupted => {
                            self.overflowed = false;
                            continue;
                        }
                    }
                }
                // A refused trial at a new destination has already been undone above.
                (Err(e), None)
                    if matches!(e.class, ErrorClass::SignInEnded | ErrorClass::PlanLimit) =>
                {
                    if let Some(o) = self.plan_stop(e.class, cancel).await {
                        return Ok(o);
                    }
                    resend = true;
                    continue;
                }
                (Err(e), None) => return Ok(stopped_by(e.class)),
            };
            let duration_ms = millis(self.clock.now(), started);

            // Charged before anything below can fail, so a paid turn always counts.
            let (cost, billing) = self.charge(access, Some(&usage));
            self.turns += 1;
            self.prompt_tokens = usage.prompt_tokens();
            self.last_ok = req.messages.len();
            self.background.last_input = Some(source);
            self.prefix_unmeasured = false;
            self.overflowed = false;
            self.trial = None;
            let request = self.request_meta(&req, provider_id, access)?;
            skills::redact_calls(&mut message, &self.scanner);
            self.history.push(message.clone());
            self.origins.push(Some(Destination::of(&self.cfg.model)));
            self.publish_size();
            let draft = holding && stop == StopReason::EndTurn;
            let private = if draft {
                let bytes = serde_json::to_vec(&message)
                    .map_err(|_| StoreError::Corrupt("could not encode private draft".into()))?;
                Some(self.store.put_verified_blob(&self.lock, &bytes)?)
            } else {
                None
            };
            let (turn_seq, ts) = self.log_with_time(&LogEvent::ModelTurn {
                draft: private,
                model: req.model,
                request,
                message: if draft {
                    Message {
                        role: Role::Assistant,
                        content: vec![],
                    }
                } else {
                    message.clone()
                },
                usage,
                cost_usd: cost,
                stop: stop.clone(),
                duration_ms,
                billing,
                compaction: None,
            })?;
            self.set_context(ContextReading {
                tokens: self.prompt_tokens,
                estimated: false,
            });
            if holding && !draft {
                self.show_message(&message, ts);
            }
            // Mark the boundary before publishing TurnDone. Chat can still
            // be busy for the entire capture, so its queue alone cannot tell
            // whether a message belongs to this request or the next.
            if matches!(stop, StopReason::EndTurn)
                && self.changes.is_some()
                && let Some(inbox) = &self.inbox
            {
                inbox.set_request_closing(true);
            }
            self.show(LiveEvent::TurnDone {
                ts,
                usage,
                cost_usd: cost,
            });

            // An unattended supervisor can have an inbox even at the
            // final answer. Let the next flush prove there is more work.
            if !resent
                && (matches!(stop, StopReason::EndTurn)
                    && !draft
                    && self.inbox.is_some()
                    && !self.policy.unattended
                    || matches!(stop, StopReason::ToolUse | StopReason::MaxTokens)
                        && has_tool_use(&message))
            {
                self.speculate()?;
            }
            let cut_off = match stop {
                StopReason::EndTurn => {
                    if draft {
                        if self.review_answer(turn_seq, &message).await? {
                            continue;
                        }
                    } else if let Some(changes) = &mut self.changes {
                        let policy = self.overlay.apply(&self.policy, self.task);
                        let warn = changes
                            .propose(&self.ctx, policy, self.inbox.as_deref(), None, |_| ())
                            .await
                            .is_some_and(|(warn, ())| warn);
                        if self.turn.is_cancelled() {
                            continue;
                        }
                        if warn {
                            let notice = changes.fallback();
                            self.show_fallback(notice);
                            self.queue_events(vec![LeadEvent::runtime(notice)]);
                        }
                    }
                    let done = TurnOutcome::Completed {
                        text: message_text(&message),
                    };
                    match self.pause(Pause::EndTurn, done, cancel).await {
                        Some(o) => return Ok(o),
                        None => continue,
                    }
                }
                StopReason::Refusal => return Ok(TurnOutcome::Refused),
                // Resend: the paused message is already in history.
                StopReason::PauseTurn => {
                    resend = true;
                    continue;
                }
                StopReason::MaxTokens if !has_tool_use(&message) => {
                    return Ok(TurnOutcome::Truncated);
                }
                StopReason::MaxTokens => true,
                StopReason::ToolUse if has_tool_use(&message) => false,
                StopReason::ToolUse | StopReason::Other(_) => {
                    return Ok(TurnOutcome::Failed {
                        class: ErrorClass::Invalid,
                    });
                }
            };
            match self.answer_tools(&message, cut_off, &turn).await? {
                Answers::Done => {}
                // Ended or paused at the loop's top.
                Answers::Interrupted => continue,
                // The call's result is already first in the next user message (Ruling 67).
                Answers::Reported(report) => {
                    let done = TurnOutcome::Reported {
                        report: report.clone(),
                    };
                    if let Some(o) = self.pause(Pause::Reported(report), done, cancel).await {
                        return Ok(o);
                    }
                }
            }
        }
    }

    /// A plan stop on the request itself or on an overflow summary. Only a lead in
    /// a chat waits for the person. `None` sends the same request again.
    async fn plan_stop(
        &mut self,
        class: ErrorClass,
        cancel: &CancellationToken,
    ) -> Option<TurnOutcome> {
        let stop = stopped_by(class.clone());
        if self.cfg.role != AgentRole::Lead || self.policy.unattended {
            return Some(stop);
        }
        // The person may have chosen the key while this request was in flight.
        if self.access.due(&self.provider).is_some() {
            return None;
        }
        self.pause(Pause::PlanStopped(class), stop, cancel).await
    }

    /// Waits on the inbox for `why`. `None` when it resumed the session, with its events
    /// queued for the next user message; otherwise the outcome to end with: `stop`, or
    /// `Interrupted` if `cancel` fired. Without an inbox, always `stop`.
    ///
    /// After an end of turn the next request needs a user message, so an empty resume
    /// waits again.
    async fn pause(
        &mut self,
        why: Pause,
        stop: TurnOutcome,
        cancel: &CancellationToken,
    ) -> Option<TurnOutcome> {
        if !matches!(why, Pause::EndTurn | Pause::Reported(_)) {
            self.estimate_context();
        }
        if matches!(why, Pause::Interrupted) {
            self.release_request().await;
        }
        let Some(inbox) = self.inbox.clone() else {
            return Some(stop);
        };
        // Except at a plan stop, an interrupt here is for the turn a resume starts.
        if let Some(i) = &self.interrupt {
            i.disarm();
        }
        self.show(LiveEvent::Paused(why.clone()));
        if why == Pause::Interrupted && !self.policy.unattended {
            // Esc ends the lead's check but keeps chat open. Release now,
            // before another prompt or quit. Interrupting the critic itself
            // has already discarded the draft.
            self.release_held_answer();
        }
        loop {
            // Do not restart the inbox wait (or consume an event twice)
            // when a private stream finishes while the chat is idle.
            let mut waiting = inbox.wait(why.clone(), cancel);
            let events = tokio::select! {
                biased;
                done = self.collect(None), if self.running() => {
                    if let Err(e) = done {
                        tracing::error!(error = %e, "collecting the summary failed");
                        return Some(TurnOutcome::Failed { class: ErrorClass::Invalid });
                    }
                    waiting.await
                }
                events = &mut waiting => events,
            };
            if cancel.is_cancelled() {
                // Taken but never sent: logged as undelivered when the run ends.
                self.queue_events(events.unwrap_or_default());
                return Some(TurnOutcome::Interrupted);
            }
            match events {
                None => return Some(stop),
                Some(ev) if ev.is_empty() && matches!(why, Pause::EndTurn | Pause::Interrupted) => {
                }
                Some(ev) => {
                    // Esc while idle at a plan stop cannot cancel the resend.
                    if matches!(why, Pause::PlanStopped(_))
                        && let Some(i) = &self.interrupt
                    {
                        i.clear();
                    }
                    // What follows is a new turn, with a fresh interrupt.
                    self.arm(cancel);
                    let asked = ev.iter().any(|event| event.human);
                    // A command is judged as a new request, without the skills of the old one.
                    // Those hold on if none of the person's messages is accepted.
                    let active = if asked
                        && matches!(why, Pause::EndTurn | Pause::Interrupted)
                        && let Some(skills) = &mut self.skills
                    {
                        Some(skills.take_active())
                    } else {
                        None
                    };
                    let ev = match self.run_typed_events(ev, Some(&why)).await {
                        Ok(ev) => ev,
                        Err(e) => {
                            tracing::error!(error = %e, "running a typed command failed");
                            return Some(TurnOutcome::Failed {
                                class: ErrorClass::Invalid,
                            });
                        }
                    };
                    let spoken = ev.iter().any(|event| event.human);
                    if !spoken
                        && let Some(active) = active
                        && let Some(skills) = &mut self.skills
                    {
                        skills.put_active(active);
                    }
                    let new_request = matches!(why, Pause::Interrupted)
                        || ev
                            .iter()
                            .any(|e| skill_shell::starts_request(Some(&why), e));
                    if asked && skills::still_waits(&why, &ev) {
                        // Their messages went back to them, and anything else waits for the
                        // next one. That wait is a new one.
                        self.queue_events(ev);
                        if let Some(i) = &self.interrupt {
                            i.disarm();
                        }
                        if matches!(why, Pause::PlanStopped(_)) {
                            self.show(LiveEvent::Paused(why.clone()));
                        }
                        continue;
                    }
                    self.queue_events(ev);
                    if new_request && let Some(notice) = self.begin_request().await {
                        self.queue_events(vec![LeadEvent::runtime(notice)]);
                    }
                    self.show(LiveEvent::Resumed);
                    return None;
                }
            }
        }
    }

    /// Starts a turn: a fresh signal that `cancel` or the interrupt ends, which the tools
    /// run under too.
    fn arm(&mut self, cancel: &CancellationToken) {
        if self.changes.is_some()
            && let Some(inbox) = &self.inbox
        {
            inbox.set_request_closing(false);
        }
        self.turn = match &self.interrupt {
            Some(i) => i.arm(cancel),
            None => cancel.child_token(),
        };
        self.ctx.cancel = self.turn.clone();
        self.reviews.set_turn(self.turn.clone());
    }

    /// Adds `events` to the next user message, after its tool results.
    fn queue_events(&mut self, events: Vec<LeadEvent>) {
        for event in &events {
            if let Some(line) = &event.critic_notice {
                self.show(LiveEvent::CriticNotice(line.clone()));
                self.show(LiveEvent::SpendChanged);
            }
        }
        self.events.extend(events);
    }

    /// Sends the next user message to history, if it has anything, then the pending system
    /// messages. Called only as a request is built, so queued events are delivered.
    fn flush(&mut self) -> Result<(), StoreError> {
        let deliveries: Vec<_> = self.events.iter().filter_map(|e| e.review).collect();
        self.flush_with_review(None)?;
        for id in deliveries {
            self.reviews.sent(id);
        }
        Ok(())
    }

    fn flush_with_review(&mut self, review: Option<u64>) -> Result<(), StoreError> {
        self.tell_changes();
        let mut content = std::mem::take(&mut self.outbox);
        // Human messages and runtime events both go as text; a runtime event's text already
        // carries any envelope it needs. Only a human message goes unredacted.
        let mut typed = Vec::new();
        let mut human = Vec::new();
        let mut sent = Vec::new();
        let mut review = review;
        for ev in std::mem::take(&mut self.events) {
            if let Some(id) = ev.review {
                // One history entry per delivery marker, even if two tasks
                // reached the same safe point. Send them in the same request.
                if review.is_some() {
                    let ts = self.push_answers_with_review(
                        std::mem::take(&mut content),
                        &typed,
                        review,
                    )?;
                    sent.push((ts, std::mem::take(&mut human)));
                    typed.clear();
                }
                review = Some(id);
            }
            if ev.human {
                typed.push(content.len());
                human.push(ev.text.clone());
            }
            content.push(text(ev.text));
        }
        self.queue_typed();
        let ts = self.push_answers_with_review(content, &typed, review)?;
        // Echo only after the whole batch succeeds, with each message
        // attached to the history record that carries it.
        for (ts, texts) in sent.into_iter().chain([(ts, human)]) {
            if let Some(ts) = ts
                && !texts.is_empty()
            {
                self.show(LiveEvent::HumanSent { ts, texts });
            }
        }
        self.show_active();
        Ok(())
    }

    /// At the end of a run: logs the tool results not yet sent, so history holds no dangling
    /// call, and the queued events as undelivered, since no request will carry them.
    fn settle(&mut self) -> Result<(), StoreError> {
        let content = std::mem::take(&mut self.outbox);
        self.push_answers(content, &[])?;
        self.typed.clear();
        if !self.events.is_empty() {
            let mut events = Vec::new();
            for ev in std::mem::take(&mut self.events) {
                let text = if ev.human {
                    ev.text
                } else {
                    self.redact(ev.text, true)?
                };
                events.push(UndeliveredEvent {
                    text,
                    human: ev.human,
                });
            }
            self.log(&LogEvent::UndeliveredEvents { events })?;
        }
        Ok(())
    }

    fn queue_skill(&mut self, skill: SkillPlacement, body: String) {
        self.pending_system.push((
            body,
            InstructionPlacement {
                block: self.pending_system.len(),
                paths: Vec::new(),
                skill: Some(skill),
            },
        ));
    }

    /// Appends `content` as a user message, if it has anything, then the pending system
    /// messages. The blocks at the indices in `typed` are a human's messages.
    fn push_answers(
        &mut self,
        content: Vec<ContentBlock>,
        typed: &[usize],
    ) -> Result<(), StoreError> {
        self.push_answers_with_review(content, typed, None)
            .map(|_| ())
    }

    fn push_answers_with_review(
        &mut self,
        content: Vec<ContentBlock>,
        typed: &[usize],
        review: Option<u64>,
    ) -> Result<Option<Timestamp>, StoreError> {
        let ts = if content.is_empty() {
            None
        } else {
            let instructions = std::mem::take(&mut self.outbox_instructions);
            Some(self.push_history_with_review(
                Message {
                    role: Role::User,
                    content,
                },
                typed,
                instructions,
                review,
            )?)
        };
        // Keep the whole batch together. A second system message would otherwise
        // be deferred until after the next answer.
        if !self.pending_system.is_empty() {
            let (blocks, placements): (Vec<_>, Vec<_>) = self
                .pending_system
                .drain(..)
                .map(|(body, placement)| (text(body), placement))
                .unzip();
            let offset = self.outbox.len();
            if let Some(m) = place_system(&self.history, &mut self.outbox, blocks) {
                self.push_history(m, &[], placements)?;
            } else {
                for mut placement in placements {
                    placement.block += offset;
                    self.outbox_instructions.push(placement);
                }
            }
        }
        Ok(ts)
    }

    fn charge(&mut self, access: Access, usage: Option<&Usage>) -> (Decimal, Option<Billing>) {
        charge_attempt(access, &self.price, usage, &mut self.spend, &self.meter)
    }

    /// The same owned prefix, settings and cache key for either kind of request.
    fn request(&self, n: usize) -> ModelRequest {
        ModelRequest {
            model: self.cfg.model.model.clone(),
            system: self.system.clone(),
            messages: self.history[..n].to_vec(),
            origins: self.origins[..n].to_vec(),
            tools: self.specs.clone(),
            max_tokens: self.cfg.max_tokens,
            effort: self.effort.get(),
            cache_intent: self.cfg.cache_intent,
            session_key: Some(self.id().to_string()),
        }
    }

    /// Both the summarized prefix and the input that will keep its tail must be safe.
    fn can_compact(&self, n: usize) -> bool {
        self.outbox.is_empty()
            && self.pending_system.is_empty()
            && self.history.len() == self.origins.len()
            && safe_cut(&self.history, n)
    }

    /// Answers every tool call in `message` in the next user message, and queues any
    /// instruction files the calls brought in as a system message after it. Calls in a
    /// message cut off by `max_tokens` do not run: a call the limit cut off (the message's
    /// last block, or one whose input did not parse) is told to split the work, and every
    /// other call to send again. If `cancel` fires, calls not yet run get an error result,
    /// so history stays well formed.
    async fn answer_tools(
        &mut self,
        message: &Message,
        cut_off: bool,
        cancel: &CancellationToken,
    ) -> Result<Answers, StoreError> {
        let mut results = Vec::new();
        let mut touched = Vec::new();
        let mut interrupted = false;
        let mut report = None;
        let last_block = message.content.len().checked_sub(1);
        for (i, block) in message.content.iter().enumerate() {
            let ContentBlock::ToolUse {
                id, name, input, ..
            } = block
            else {
                continue;
            };
            let started = self.clock.now();
            let first_pending = self.pending_system.len();
            let out = if interrupted || cancel.is_cancelled() {
                interrupted = true;
                ToolOutput::error("interrupted by the user before this call ran")
            } else if cut_off {
                // The limit cut off a call only if it is the message's last block or its
                // input did not parse.
                let was_cut = Some(i) == last_block || input.get(INVALID_JSON_KEY).is_some();
                let reason = if was_cut {
                    "the response hit its output token limit while writing this call, so it \
                     did not run; split the work into smaller steps, such as several smaller \
                     writes or edits"
                } else {
                    "not run because the response was cut off at its output token limit \
                     after this call; send it again"
                };
                self.log_call(
                    id,
                    name,
                    input,
                    Decision::Deny {
                        reason: reason.into(),
                    },
                )?;
                ToolOutput::error(reason)
            } else {
                match self.call_tool(id, name, input, cancel).await? {
                    Some(out) => {
                        if !out.is_error
                            && FILE_TOOLS.contains(&name.as_str())
                            && let Some(p) = ["file_path", "path"]
                                .iter()
                                .find_map(|k| input.get(k).and_then(Value::as_str))
                        {
                            let path = guard(&self.ctx.cwd).join(p);
                            if !matches!(name.as_str(), "Glob" | "Grep") {
                                self.discover_skills(&path);
                            }
                            touched.push(path);
                        }
                        if !out.is_error
                            && report.is_none()
                            && self.cfg.final_tool == Some(name.as_str())
                        {
                            report = Some(input.clone());
                        }
                        out
                    }
                    None => {
                        interrupted = true;
                        // The call's commands, and any it started, stop with it.
                        let groups = self.groups.clone();
                        let _ = tokio::task::spawn_blocking(move || groups.kill_all()).await;
                        ToolOutput::error("interrupted by the user; the call was stopped")
                    }
                }
            };
            // A tool's own result was redacted as it returned; this covers the harness's
            // answers too, so the record matches what history gets.
            let out = ToolOutput {
                content: self.redact(out.content, true)?,
                ..out
            };
            let skill_activation = self.save_skill_activation(first_pending)?;
            self.record_result(id, name, &out, skill_activation, started)?;
            self.show_active();
            results.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: out.content,
                is_error: out.is_error,
                extra: Map::new(),
            });
        }
        self.outbox.extend(results);

        let mut files = Vec::new();
        if let Some(od) = &mut self.on_demand {
            for p in &touched {
                // A searched directory brings in its own instruction files too.
                files.extend(od.on_path(p, self.fs.as_ref()));
            }
        }
        if !files.is_empty() {
            let body: Vec<String> = files.iter().map(instruction_text).collect();
            // The paths in the log must be redacted just like the text that carries them.
            let paths = files
                .iter()
                .map(|f| PathBuf::from(self.scanner.redact(&f.path.to_string_lossy()).text))
                .collect();
            self.pending_system.push((
                body.join("\n\n"),
                InstructionPlacement {
                    block: self.pending_system.len(),
                    paths,
                    skill: None,
                },
            ));
        }
        Ok(match (interrupted, report) {
            (true, _) => Answers::Interrupted,
            (false, Some(r)) => Answers::Reported(r),
            (false, None) => Answers::Done,
        })
    }

    /// Record what a call returned, for the log, a later resume and the chat.
    fn record_result(
        &mut self,
        id: &str,
        name: &str,
        out: &ToolOutput,
        skill_activation: Option<SkillActivation>,
        started: Instant,
    ) -> Result<(), StoreError> {
        // Without a record, a resume reports that a command is missing. An
        // interrupted command leaves its own record once it has started.
        let unseen = std::mem::take(&mut self.unseen);
        let call = self
            .called
            .take()
            .or_else(|| (name == "Bash" && !unseen).then_some(Call::Unrelated));
        if let Some(call) = call
            && self.reviewer().is_some_and(|c| c.depth == Depth::Context)
        {
            self.log(&LogEvent::CriticCall {
                id: id.to_owned(),
                call,
            })?;
        }
        let (_, ts) = self.log_with_time(&LogEvent::ToolResult {
            id: id.to_owned(),
            content: out.content.clone(),
            skill_activation,
            pointer: out.pointer.clone(),
            // A plain result can point to bytes already labelled by the supervisor.
            pointer_source: out
                .pointer
                .as_ref()
                .and_then(|r| self.stored.get(&r.sha256))
                .and_then(|(_, source)| source),
            is_error: out.is_error,
            duration_ms: millis(self.clock.now(), started),
        })?;
        self.show(LiveEvent::ToolResult {
            ts,
            id: id.to_owned(),
            content: out.content.clone(),
            is_error: out.is_error,
        });
        Ok(())
    }

    fn in_mode(&self, policy: &Policy, mode: PermissionMode) -> bool {
        policy.mode == mode || self.task_role.as_ref().and_then(|r| r.mode) == Some(mode)
    }

    /// Take one snapshot for the whole call. Only the decision gets the skills' rules.
    fn call_policies(&self) -> (Policy, Policy) {
        let policy = self.overlay.apply(&self.policy, self.task);
        let allowed = self.with_skill_rules(policy.clone());
        (policy, allowed)
    }

    /// The card describes everything a session grant covers. Only offer
    /// the narrower scope if it can still help inside this task.
    fn approval_details(
        &self,
        policy: &Policy,
        allowed: &Policy,
        call: &ToolCall<'_>,
        reason: &str,
    ) -> ApprovalDetails {
        use crate::ApprovalCoverage::{self as Coverage, LeadOnly, Partial, Stripped, Unnamed};

        let role = self.task_role.as_ref().and_then(|r| r.mode);
        let describe = |p: &Policy, scope, lead| {
            let grants = Some((self.overlay.as_ref(), scope));
            ApprovalDetails::describe(allowed, Some(p), role, call, reason, grants, lead)
        };
        let Some(task) = self.task.filter(|_| call.tool == "Bash") else {
            return describe(policy, GrantScope::Session, None);
        };
        let session = self.overlay.apply(&self.policy, None);
        let lead = self.approver.lead_policy();
        let mut details = describe(&session, GrantScope::Session, lead.as_ref());
        // Even with identical allow lists, a rule held for the session
        // can be new in the task. Both choices share the same wording.
        if details.coverage != Coverage::None {
            let task = describe(policy, GrantScope::Task(task), None).coverage;
            if task == Coverage::None {
                details.session_only = true;
                return details;
            }
            details.coverage = match (&details.coverage, &task) {
                (Stripped | LeadOnly { stripped: true }, _) | (_, Stripped) => Stripped,
                // If every question stops, the names include stripped rules.
                (Partial { still_ask, .. }, Unnamed) | (Unnamed, Partial { still_ask, .. })
                    if still_ask.is_empty() =>
                {
                    Stripped
                }
                (LeadOnly { .. }, _) | (_, Unnamed) => Unnamed,
                _ => details.coverage,
            };
        }
        details
    }

    /// A skill's file read still uses Skill as its name in the role's list.
    fn decide(&self, policy: &Policy, name: &str, call: ToolCall<'_>) -> Decision {
        let tool = self.tools.get(name);
        let role = self.task_role.as_ref();
        let skill = name == "Skill" && self.skills.is_some();
        if role.is_some() && (LEAD_TOOLS.contains(&name) || (tool.is_none() && !skill)) {
            return TaskRole::denied();
        }
        if self.ctx.is_scout() && tool.is_none() && !skill {
            return Decision::Deny {
                reason: format!("{name} is unavailable to a live scout"),
            };
        }
        let role = role.filter(|_| self.cfg.final_tool != Some(name));
        let in_mode = |mode| Policy {
            mode,
            ..policy.clone()
        };
        let scout = self.ctx.is_scout() && !skill && policy.mode != PermissionMode::Plan;
        let plan = scout.then(|| in_mode(PermissionMode::Plan));
        let other = role.and_then(|r| r.mode).map(in_mode);
        let judge = |call: ToolCall<'_>| {
            let policies = plan.iter().chain([policy]).chain(&other);
            let decision = strictest(policies.map(|p| evaluate(p, &call)));
            // A patch stands for a Write or Edit. A scout's extra Git check is still Bash.
            let listed = if name == "apply_patch" {
                call.tool
            } else {
                name
            };
            if role.is_some_and(|r| !r.permits(listed)) {
                return TaskRole::denied();
            }
            self.restrict_skill(call.tool, decision)
        };
        let Some(calls) = tool.and_then(|t| t.canonical(call.input)) else {
            return judge(call);
        };
        let decision = strictest(calls.iter().map(|(tool, input)| {
            judge(ToolCall {
                tool,
                input,
                cwd: call.cwd,
            })
        }));
        if role.is_some_and(|r| r.excludes(name)) {
            return TaskRole::denied();
        }
        self.restrict_skill(name, decision)
    }

    /// Decides and runs one tool call, logging the decision. `None` if `cancel` fired while
    /// it ran or while its approval was pending.
    async fn call_tool(
        &mut self,
        id: &str,
        name: &str,
        input: &Value,
        cancel: &CancellationToken,
    ) -> Result<Option<ToolOutput>, StoreError> {
        // Input that did not parse is answered before the policy sees it, so the model
        // learns to fix the JSON rather than reading a denial.
        if let Some(raw) = input.get(INVALID_JSON_KEY) {
            let why = match raw.as_str().map(serde_json::from_str::<Value>) {
                Some(Err(e)) => e.to_string(),
                _ => "it is not one JSON object".into(),
            };
            let reason = format!(
                "the tool input is not valid JSON ({why}); send the call again with its \
                 input as one complete JSON object"
            );
            self.log_call(
                id,
                name,
                input,
                Decision::Deny {
                    reason: reason.clone(),
                },
            )?;
            return Ok(Some(ToolOutput::error(reason)));
        }

        // The runtime first brings the policy up to date, so a change to it applies to this
        // call (Ruling 87).
        if let Some(inbox) = self.inbox.clone() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                _ = inbox.before_call() => {}
            }
        }
        let cwd = guard(&self.ctx.cwd).clone();
        let (policy, allowed) = self.call_policies();
        let skill =
            (name == "Skill" && self.skills.is_some()).then(|| self.resolve_skill(input, false));
        let mut decision = match &skill {
            Some(Ok(call)) => self.skill_decision(call, &allowed, &cwd, input),
            // It only says why, so nobody is asked about a name that is not a task's.
            Some(Err(_)) if self.cfg.role != AgentRole::Lead => {
                if self.task_role.as_ref().is_some_and(|r| !r.permits(name)) {
                    TaskRole::denied()
                } else {
                    Decision::Allow
                }
            }
            _ => self.decide(
                &allowed,
                name,
                ToolCall {
                    tool: name,
                    input,
                    cwd: &cwd,
                },
            ),
        };
        if skill.is_some()
            && let Decision::Ask { reason, .. } | Decision::Deny { reason } = &mut decision
        {
            *reason = crate::tag_escaped(&self.scanner.redact(reason).text);
        }
        let call_seq = self.log_call(id, name, input, decision.clone())?;
        match &decision {
            Decision::Allow => {}
            Decision::Deny { reason } => {
                return Ok(Some(ToolOutput::error(format!(
                    "permission denied: {reason}"
                ))));
            }
            Decision::Ask { reason, class } => {
                let call = ToolCall {
                    tool: name,
                    input,
                    cwd: &cwd,
                };
                // Preserve the complete scout reason and supervisor label.
                let details = if self.ctx.is_scout() {
                    ApprovalDetails {
                        home: allowed.home.clone(),
                        ..Default::default()
                    }
                } else {
                    self.approval_details(&policy, &allowed, &call, reason)
                };
                let Some(answered) = self
                    .ask_person(call, reason.clone(), *class, details, cancel)
                    .await
                else {
                    return Ok(None);
                };
                if let Answer::No { comment } = answered.answer {
                    return Ok(Some(ToolOutput::error(refusal(answered.source, comment))));
                }
            }
        }
        if let Some(call) = skill {
            let out = match call {
                Ok(call) => match self.run_skill(call_seq, call, cancel).await? {
                    Some(out) => out,
                    None => return Ok(None),
                },
                Err(why) => ToolOutput::error(why),
            };
            return Ok(Some(self.finish_tool(name, out, false)?));
        }
        if name == "TaskReview"
            && self.review_tool
            && input.get("task").is_none()
            && matches!(input["action"].as_str(), Some("skip_critic" | "fixed"))
        {
            let out = self.review_action(input);
            return Ok(Some(self.finish_tool(name, out, false)?));
        }
        self.execute(name, input, &cwd, policy, &decision, cancel)
            .await
    }

    /// Put a call to the approver, and add the rule a person chose with their yes. `None`
    /// if `cancel` fired first.
    async fn ask_person(
        &self,
        call: ToolCall<'_>,
        reason: String,
        class: AskClass,
        details: ApprovalDetails,
        cancel: &CancellationToken,
    ) -> Option<Answered> {
        let ToolCall {
            tool: name,
            input,
            cwd,
        } = call;
        let req = ApprovalRequest {
            details,
            tool: name.to_owned(),
            input: input.clone(),
            cwd: cwd.to_owned(),
            reason,
            asker: self.asker(),
            class,
        }
        .with_redacted_details(&self.scanner);
        let approver = self.approver.clone();
        let answered = tokio::select! {
            biased;
            _ = cancel.cancelled() => return None,
            a = approver.ask(req) => a,
        };
        if let Answer::YesRule { scope } = answered.answer {
            // Only a command can be granted exactly; any other call runs once.
            let command = (name == "Bash")
                .then(|| input.get("command").and_then(Value::as_str))
                .flatten();
            if let Some(c) = command
                && let Err(e) = self.overlay.add_exact(c, scope)
            {
                tracing::warn!(error = %e, "the approved rule was not added");
            }
        }
        Some(answered)
    }

    /// Run a call that passed its decision, and any question, under the `policy` that made
    /// it. `None` if `cancel` fired while it ran.
    async fn execute(
        &mut self,
        name: &str,
        input: &Value,
        cwd: &Path,
        policy: Policy,
        decision: &Decision,
        cancel: &CancellationToken,
    ) -> Result<Option<ToolOutput>, StoreError> {
        let Some(tool) = self.tools.get(name) else {
            return Ok(Some(ToolOutput::error(format!(
                "there is no tool named {name}"
            ))));
        };
        // A lead's Bash in the tasks root runs with a sidekick's stripping (review D2); a
        // sidekick's environment is stripped already.
        self.ctx.set_tasks_dir(
            policy
                .worker
                .is_none()
                .then(|| policy.tasks_dir.clone())
                .flatten(),
        );
        self.ctx
            .set_keep_remote(self.overlay.keep_remote_credentials());
        // During a takeover, the lead's reads from the tasks root arrive enveloped (Ruling
        // S34). Checked before the call, from the working directory it runs in.
        if !self.ctx.is_scout() {
            self.ctx.set_takeover_roots(takeover_roots(&policy));
        }
        let role_mode = self.task_role.as_ref().and_then(|r| r.mode);
        if matches!(name, "Grep" | "Glob") && (self.ctx.is_scout() || role_mode.is_some()) {
            // A search skips asks and denials alike, so this covers every role mode.
            let mut plan = policy.clone();
            plan.mode = PermissionMode::Plan;
            // The root's worker check covers the whole walk. File rules still apply.
            plan.worker = None;
            if matches!(decision, Decision::Ask { .. }) {
                let root = ToolCall {
                    tool: name,
                    input,
                    cwd,
                };
                apply_search_approval(&mut plan, decision, |p| self.decide(p, name, root));
            }
            self.ctx.set_scout_search_policy(plan);
        }
        let envelopes = cfg!(debug_assertions) && self.envelopes(name, input);
        // A policy or the file itself can change during an approval wait.
        // Arm only this call. Bash samples its inputs just before spawning.
        if name == "Bash" {
            self.unseen = self.changes.is_none() && self.reviewer().is_none();
            if self.unseen {
                let roots = takeover_roots(&policy);
                self.reviews
                    .takeover_unseen(roots.iter().filter_map(|r| task_of(r)));
            } else {
                self.ctx
                    .record_bash(self.overlay.apply(&self.policy, self.task));
            }
        }
        let landed = self.inbox.as_ref().and_then(|i| i.landed_through());
        let takeover = name == "TaskReview"
            && input["action"] == "finish_takeover"
            && self.reviewer().is_some();
        let out = if takeover {
            // The runner must settle a cancelled attempt, including any
            // terminal usage ready in the same poll, before we drop it.
            let out = tool.call(input.clone(), &self.ctx).await;
            let event = self.reviews.take_action();
            if cancel.is_cancelled() {
                if let Some(seq) = event.and_then(|e| e.review) {
                    self.reviews.discard_feedback(seq);
                }
                self.held_answer = None;
                None
            } else {
                if let Some(event) = event {
                    self.queue_events(vec![event]);
                }
                Some(out)
            }
        } else {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                out = tool.call(input.clone(), &self.ctx) => Some(out),
            }
        };
        let Some(out) = out else {
            // The command may have edited files before it was stopped.
            self.observe(None, landed, &policy);
            return Ok(None);
        };
        let edit = (!out.is_error && matches!(name, "Write" | "Edit" | "apply_patch"))
            .then(|| {
                ["file_path", "path"]
                    .iter()
                    .find_map(|k| input[*k].as_str())
            })
            .flatten()
            .map(|path| cwd.join(path));
        self.observe(edit, landed, &policy);
        self.finish_tool(name, out, envelopes).map(Some)
    }

    /// Give the command that just ran, or the file just edited, to the work
    /// it belongs to. `called` holds the same facts for the log.
    fn observe(&mut self, edit: Option<PathBuf>, landed: Option<LandingMark>, policy: &Policy) {
        let command = self.ctx.take_bash();
        if self.changes.is_none() && self.idle_changes.is_none() {
            return;
        }
        if let Some(record) = command {
            let run = &record.invocation;
            // A path with a marker in it names no directory. A later review
            // then keeps only the program and its status.
            let cwd = self.scanner.redact(&run.cwd().to_string_lossy()).text;
            let ran = Ran {
                status: record.status,
                cwd: cwd.into(),
                task: run.takeover_root().and_then(task_of),
                unmatched: run.unmatched().iter().filter_map(|r| task_of(r)).collect(),
                writes: run.writes_files(),
                landed,
            };
            self.reviews.observe_unmatched(&ran.unmatched);
            match ran.task {
                Some(task) => self.reviews.observe_command(task, record, &ran),
                None => {
                    if let Some(changes) = &mut self.changes {
                        changes.record_command(record, &ran);
                    }
                }
            }
            self.called = Some(Call::Command(ran));
        } else if let Some(path) = edit {
            let path = fusor_tools::review::normalize(&path);
            let roots = takeover_roots(policy);
            let task = roots.iter().find(|root| path.starts_with(root));
            self.called = Some(if let Some(task) = task.and_then(|root| task_of(root)) {
                self.reviews.takeover_edited(task);
                Call::Edited(Some(task))
            } else if fusor_tools::review::PathChecks::new(policy)
                .relative(&path)
                .is_some()
            {
                if let Some(changes) = &self.changes {
                    changes.mark_edited();
                }
                Call::Edited(None)
            } else {
                Call::Unrelated
            });
        }
    }

    fn finish_tool(
        &self,
        name: &str,
        out: ToolOutput,
        envelopes: bool,
    ) -> Result<ToolOutput, StoreError> {
        // Redacted before anything below stores, logs or sends it, an envelope included: its
        // nonce check has passed, and a marker cannot hold a nonce (Ruling S10). An envelope
        // is redacted piece by piece, so its body cannot erase its closing tag.
        let framed = out.untrusted.is_some();
        let out = ToolOutput {
            content: self.redact(out.content, framed)?,
            ..out
        };
        // An enveloped result sized itself under the cap and is never cut (Ruling 69).
        if let Some(source) = out.untrusted.clone() {
            return Ok(self.backstop(out, &source));
        }
        debug_assert!(
            !(envelopes && out.content.contains("<untrusted-data id=")),
            "{name}'s result carries an untrusted-data envelope but does not set `untrusted` \
             (Ruling 69)"
        );
        if out.pointer.is_some() {
            return Ok(out);
        }
        let captured = Captured::in_memory(out.content.into_bytes());
        let capped = cap_output(
            captured,
            out.is_error,
            self.cfg.cap_chars,
            &self.store,
            &self.lock,
        );
        if let Some(r) = &capped.pointer {
            self.ctx.remember_blob(r);
        }
        Ok(capped)
    }

    /// An enveloped result from `source`, as the model gets it. One within
    /// `page_cap(cap_chars)` passes whole. One over it anyway (Ruling 84) is stored whole as
    /// a blob labelled with `source`, so ReadStored returns it only inside an envelope, and
    /// the model gets a trusted notice naming the pointer. If it cannot be stored or labelled,
    /// it is withheld.
    fn backstop(&self, out: ToolOutput, source: &str) -> ToolOutput {
        let chars = out.content.chars().count();
        if chars <= page_cap(self.cfg.cap_chars) {
            return out;
        }
        let withheld = || ToolOutput::error(withheld_notice(source));
        let r = match self.store.put_blob(&self.lock, out.content.as_bytes()) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "storing an enveloped result failed; withheld");
                return withheld();
            }
        };
        if let Err(e) = self.stored.remember_labelled(&r, source) {
            tracing::error!(error = %e, "labelling an enveloped result failed; withheld");
            return withheld();
        }
        ToolOutput {
            content: format!(
                "[fusor: the {source} result holds {chars} characters, more than one result \
                 holds; it is stored whole at {r}. Read it with ReadStored, which returns it \
                 one page at a time inside an untrusted-data envelope]"
            ),
            is_error: out.is_error,
            pointer: Some(r),
            untrusted: None,
        }
    }

    /// Whether `name` called with `input` is a tool whose result carries an untrusted-data
    /// envelope (Ruling 69): `ReadDiff`, `Landing`, `ReadStored` over a labelled blob, and a
    /// takeover read with `Read`, `Grep`, `Glob` or `Bash` (Ruling S34). Other calls return
    /// raw text, which may quote the tag.
    fn envelopes(&self, name: &str, input: &Value) -> bool {
        match name {
            "ReadDiff" | "Landing" => true,
            "ReadStored" => input
                .get("pointer")
                .and_then(Value::as_str)
                .and_then(|p| p.strip_prefix("fusor://blob/"))
                .and_then(|sha| self.stored.get(sha))
                .is_some_and(|(_, label)| label.is_some()),
            _ => self.ctx.takes_over(name, input),
        }
    }

    /// Who this session's approval requests come from.
    fn asker(&self) -> Asker {
        debug_assert!(
            self.cfg.role != AgentRole::Sidekick || self.task.is_some(),
            "a sidekick session needs its task"
        );
        match (self.cfg.role, self.task) {
            (AgentRole::Sidekick, Some(task)) => Asker::Sidekick {
                task,
                model: self.cfg.model.model.clone(),
            },
            _ => Asker::Lead,
        }
    }
    fn log_call(
        &self,
        id: &str,
        name: &str,
        input: &Value,
        decision: Decision,
    ) -> Result<u64, StoreError> {
        let (seq, ts) = self.log_with_time(&LogEvent::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            input: input.clone(),
            decision: decision.clone(),
        })?;
        // Read only for a live view, and only for a call that may run.
        let (before, existing) =
            if self.live.is_some() && !matches!(decision, Decision::Deny { .. }) {
                self.file_before(name, input)
            } else {
                (None, false)
            };
        self.show(LiveEvent::ToolCall {
            ts,
            id: id.to_owned(),
            name: name.to_owned(),
            input: input.clone(),
            decision,
            before,
            existing,
        });
        Ok(seq)
    }

    /// The text of the file a file-changing call acts on, read before it runs, so a live
    /// view can show what the call changed, and whether that file exists as a regular file
    /// (its text may still be too large to read).
    fn file_before(&self, name: &str, input: &Value) -> (Option<String>, bool) {
        let key = match name {
            "Write" | "Edit" => "file_path",
            "apply_patch" => "path",
            _ => return (None, false),
        };
        let Some(p) = input.get(key).and_then(Value::as_str) else {
            return (None, false);
        };
        let path = guard(&self.ctx.cwd).join(p);
        let existing = std::fs::metadata(&path).is_ok_and(|m| m.is_file());
        // Bounded, and never a FIFO or device, which the tool would refuse anyway.
        (fusor_tools::file_before(&path), existing)
    }

    /// Redacts `message`, then logs it as sent and appends it to history. Every text and
    /// tool-result block is redacted, except the blocks at the indices in `typed`, which a
    /// person typed and go as given (Ruling S10).
    fn push_history(
        &mut self,
        message: Message,
        typed: &[usize],
        instructions: Vec<InstructionPlacement>,
    ) -> Result<Timestamp, StoreError> {
        self.push_history_with_review(message, typed, instructions, None)
    }

    fn push_history_with_review(
        &mut self,
        mut message: Message,
        typed: &[usize],
        instructions: Vec<InstructionPlacement>,
        review: Option<u64>,
    ) -> Result<Timestamp, StoreError> {
        for (i, block) in message.content.iter_mut().enumerate() {
            if typed.contains(&i) {
                continue;
            }
            if let ContentBlock::Text { text: t, .. }
            | ContentBlock::ToolResult { content: t, .. } = block
            {
                *t = self.redact(std::mem::take(t), true)?;
            }
        }
        for placement in &instructions {
            if let ContentBlock::Text { text, .. } = &message.content[placement.block] {
                if let Some(skill) = &placement.skill {
                    self.skill_history
                        .record(self.history.len(), skill.clone(), text.clone());
                } else {
                    self.placed.push((self.history.len(), text.clone()));
                }
            }
        }
        let skill_catalog = self.save_skill_catalog()?;
        let (seq, ts) = self.log_with_time(&LogEvent::HistoryMessage {
            review,
            skill_catalog,
            message: message.clone(),
            instructions: Some(instructions),
            typed: (message.role == Role::User).then(|| typed.to_vec()),
        })?;
        if message.role == Role::User {
            self.spoke = !typed.is_empty();
            if let Some(changes) = &mut self.changes {
                let starting = changes.work().is_none();
                for &index in typed {
                    if let ContentBlock::Text { text, .. } = &message.content[index] {
                        changes.typed(seq, index, text);
                    }
                }
                if starting && let Some(work) = changes.work() {
                    self.early = None;
                    // HistoryMessage is already durable. A review-only failure
                    // cannot undo it or keep this message out of live history.
                    let (baseline, checkpoint) = changes.baseline(&self.store, &self.lock);
                    let unpinned = baseline.is_some() && checkpoint.is_none();
                    let notice = match self.reviews.start(work, baseline, checkpoint, self.rounds) {
                        Err(_) => Some(
                            "Critic review skipped. Could not record the start of this request.",
                        ),
                        Ok(_) if unpinned => Some(
                            "Could not save the review checkpoint. A resumed review will miss earlier edits.",
                        ),
                        Ok(_) => None,
                    };
                    if let Some(notice) = notice {
                        tracing::warn!("{notice}");
                        self.show(LiveEvent::CriticNotice(notice.into()));
                    }
                }
            }
        }
        self.history.push(message);
        self.origins.push(None);
        self.publish_size();
        Ok(ts)
    }

    /// `text` with every secret the scanner finds replaced by its marker. A redaction is
    /// logged as `SecretRedacted`, naming the kinds and never a value; text with no hit is
    /// returned as it was. `framed` text is the harness's, holding envelopes and event tags:
    /// each piece between the tags is redacted on its own ([`redact_framed`]). A tool's own
    /// result is not framed, so a tag-shaped string in a file cannot cut a key's redaction
    /// short. Redacting text again changes nothing, framed or not.
    fn redact(&self, text: String, framed: bool) -> Result<String, StoreError> {
        let r = if framed {
            redact_framed(&self.scanner, &text)
        } else {
            self.scanner.redact(&text)
        };
        if r.hits.is_empty() {
            return Ok(text);
        }
        let mut kinds: Vec<String> = Vec::new();
        for h in &r.hits {
            if !kinds.contains(&h.kind) {
                kinds.push(h.kind.clone());
            }
        }
        self.log(&LogEvent::SecretRedacted {
            kinds,
            count: u32::try_from(r.hits.len()).unwrap_or(u32::MAX),
        })?;
        Ok(r.text)
    }

    /// Record the request that was sent, even if a model switch is pending.
    fn request_meta(
        &self,
        req: &ModelRequest,
        provider: ProviderId,
        access: Access,
    ) -> Result<RequestMeta, StoreError> {
        request_meta(&self.store, &self.lock, req, provider, access)
    }

    fn log(&self, ev: &LogEvent) -> Result<u64, StoreError> {
        self.log_with_time(ev).map(|(seq, _)| seq)
    }

    fn log_with_time(&self, ev: &LogEvent) -> Result<(u64, Timestamp), StoreError> {
        if self.ctx.is_scout()
            && matches!(ev, LogEvent::ModelTurn { .. } | LogEvent::ToolCall { .. })
        {
            let logged = crate::scanning::redact_scout_log(&self.scanner, ev);
            return self.store.append_with_time(&self.lock, &logged);
        }
        self.store.append_with_time(&self.lock, ev)
    }

    /// Sends `ev` to the live channel, if there is one and anyone still reads it.
    fn show(&self, ev: LiveEvent) {
        if let Some(live) = &self.live {
            let _ = live.send(ev);
        }
    }
}

fn request_meta(
    store: &SessionStore,
    lock: &LiveLock,
    req: &ModelRequest,
    provider: ProviderId,
    access: Access,
) -> Result<RequestMeta, StoreError> {
    let (cache_tier, max_tokens) = match access {
        Access::Metered => (
            family(provider, &req.model).resolve(req.cache_intent),
            Some(req.max_tokens),
        ),
        Access::Plan => (CacheTier::Auto, None),
    };
    Ok(RequestMeta {
        effort: req.effort,
        cache_intent: req.cache_intent,
        cache_tier,
        max_tokens,
        prefix: store.put_blob(lock, &prefix_bytes(req))?,
        message_count: u32::try_from(req.messages.len()).unwrap_or(u32::MAX),
    })
}

/// A lead's takeover write roots (Ruling S34): the overlay's write roots under the tasks
/// root, compared as given and canonical, or every write root when no tasks root is set. A
/// sidekick has none.
fn takeover_roots(policy: &Policy) -> Vec<PathBuf> {
    if policy.worker.is_some() {
        return Vec::new();
    }
    let forms = |p: &Path| -> Vec<PathBuf> {
        std::iter::once(p.to_path_buf())
            .chain(std::fs::canonicalize(p).ok())
            .collect()
    };
    let tasks = policy.tasks_dir.as_deref().map(forms);
    policy
        .extra_write_roots
        .iter()
        .filter(|r| {
            tasks
                .as_ref()
                .is_none_or(|t| forms(r).iter().any(|r| t.iter().any(|t| r.starts_with(t))))
        })
        .cloned()
        .collect()
}

/// A directory approval covers the ask that prompted it for this walk only.
/// Probe each ask on the original root with the policy's own path and tool
/// matching. Child-only rules must still get a chance to match, even when
/// the approved rule came first. Leave non-rule asks (e.g. unresolved links)
/// alone.
fn apply_search_approval(
    plan: &mut Policy,
    approved: &Decision,
    decide: impl Fn(&Policy) -> Decision,
) {
    let mut probe = plan.clone();
    probe.ask.clear();
    if decide(&probe) != Decision::Allow {
        return;
    }
    plan.ask.retain(|rule| {
        probe.ask.clear();
        probe.ask.push(rule.clone());
        decide(&probe) != *approved
    });
}

/// Keep the first reason among equally strict decisions.
pub(crate) fn strictest(decisions: impl Iterator<Item = Decision>) -> Decision {
    let (mut person, mut reviewable) = (None, None);
    for d in decisions {
        let first = match d {
            Decision::Deny { .. } => return d,
            Decision::Ask {
                class: AskClass::Person,
                ..
            } => &mut person,
            Decision::Ask { .. } => &mut reviewable,
            Decision::Allow => continue,
        };
        first.get_or_insert(d);
    }
    person.or(reviewable).unwrap_or(Decision::Allow)
}

/// What an ask refused for want of anyone to answer it returns.
const NOBODY_CAN_APPROVE: &str = "not run: nobody can approve this now";
/// How a refused ask's result begins, one per source that answers.
const REFUSED_BY: [&str; 3] = [
    "denied by the user",
    "denied by the reviewer",
    "denied up front",
];

/// Whether a tool result is the refusal of an ask: the call never ran, so `fusor stats`
/// counts it as neither a call nor a failure. The log records the answer only as this text.
pub fn refused(content: &str) -> bool {
    content.starts_with(NOBODY_CAN_APPROVE)
        || REFUSED_BY.iter().any(|who| {
            content
                .strip_prefix(who)
                .is_some_and(|rest| rest.starts_with(';') || rest.starts_with(':'))
        })
}

fn refusal(source: AnswerSource, comment: Option<String>) -> String {
    let who = match source {
        AnswerSource::Unavailable => {
            return format!("{NOBODY_CAN_APPROVE}; do not retry this command");
        }
        AnswerSource::User => REFUSED_BY[0],
        AnswerSource::Reviewer => REFUSED_BY[1],
        AnswerSource::UpFront => REFUSED_BY[2],
    };
    match comment {
        Some(c) => format!("{who}: {c}; do not retry this command"),
        None => format!("{who}; do not retry this command"),
    }
}

/// How answering a message's tool calls ended.
enum Answers {
    Done,
    /// `cancel` fired.
    Interrupted,
    /// The final tool succeeded with this input.
    Reported(Value),
}

/// After a user message send a system message. Otherwise the blocks join the
/// next user message. A system message never follows an assistant turn.
fn place_system(
    history: &[Message],
    outbox: &mut Vec<ContentBlock>,
    content: Vec<ContentBlock>,
) -> Option<Message> {
    if history.last().is_some_and(|m| m.role == Role::User) {
        Some(Message {
            role: Role::System,
            content,
        })
    } else {
        outbox.extend(content);
        None
    }
}

fn billed(access: Access, price: &ModelPrice, usage: &Usage) -> (Decimal, Option<Billing>) {
    match access {
        Access::Metered => (turn_cost(price, usage), None),
        Access::Plan => (Decimal::ZERO, Some(Billing::Plan)),
    }
}

/// The task list counts tokens even on the plan. A failed plan attempt without
/// token counts still marks every meter, just as it marks the log.
pub(crate) fn charge_attempt(
    access: Access,
    price: &ModelPrice,
    usage: Option<&Usage>,
    spend: &mut Decimal,
    meter: &SpendMeter,
) -> (Decimal, Option<Billing>) {
    let (cost, billing) = match usage {
        Some(u) => billed(access, price, u),
        None => (
            Decimal::ZERO,
            (access == Access::Plan).then_some(Billing::Plan),
        ),
    };
    if billing.is_some() {
        meter.mark_plan();
    }
    if usage.is_some() {
        *spend += cost;
        meter.charge_with_usage(cost, usage);
    }
    (cost, billing)
}

/// How a compaction ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Compacted {
    Accepted,
    Discarded,
    Transient,
    Reconsider,
    /// The history is kept.
    Rejected,
    /// The summary could not run until the person restores access.
    PlanStopped(ErrorClass),
    /// `cancel` fired.
    Interrupted,
}

/// Why the loop stopped retrying a request early.
enum Halt {
    /// The spend reached the budget.
    Budget,
    /// Logging an attempt failed.
    Log(StoreError),
}

/// Streams one response to its end: its stop reason, usage and whole message. Text deltas
/// and finished blocks go to `live` as they arrive.
pub(crate) async fn stream_turn(
    provider: &dyn Provider,
    req: &ModelRequest,
    live: Option<&mpsc::UnboundedSender<LiveEvent>>,
) -> Result<(StopReason, Usage, Message), ProviderError> {
    let mut events = provider.stream(req).await?;
    let show = |ev| {
        if let Some(live) = live {
            let _ = live.send(ev);
        }
    };
    // Tool calls run only from the finished message: a retried stream yields its completed
    // blocks again.
    while let Some(ev) = events.next().await {
        match ev? {
            StreamEvent::TextDelta(t) => show(LiveEvent::TextDelta(t)),
            StreamEvent::BlockDone(_) => show(LiveEvent::BlockDone),
            StreamEvent::Done {
                stop,
                usage,
                message,
            } => return Ok((stop, usage, message)),
        }
    }
    Err(ProviderError {
        class: ErrorClass::Dropped,
        status: None,
        message: "the response stream ended before the message finished".into(),
        usage: None,
    })
}

/// Refuses to build a request unless every history message has its origin entry. One
/// entry missing would file each later reply under its neighbour's destination, and the
/// view would then send a provider another's opaque data, or withhold its own. The
/// history is not sent: the error is of the class no retry follows.
fn attributed(messages: usize, origins: usize) -> Result<(), ProviderError> {
    if messages == origins {
        return Ok(());
    }
    Err(ProviderError {
        class: ErrorClass::Invalid,
        status: None,
        message: format!(
            "internal error: {messages} history messages have {origins} origins; not sent"
        )
        .into(),
        usage: None,
    })
}

/// Whether the new destination refused a request in a way that would leave the person
/// there, unable to go on (decision D23): an HTTP error of a class the session does not
/// retry. A refusal the program makes itself has no status (the secret scan, the spend
/// meter) or a 2xx one (an answer that is not an event stream), and is not the provider's.
fn strands(e: &ProviderError) -> bool {
    e.status.is_some_and(|status| status >= 400)
        && matches!(
            retry_action(&e.class),
            RetryAction::Pause | RetryAction::Fail
        )
}

/// The outcome for an error `with_retries` gave up on. Any rate limit it returns waited
/// past its budget, or the session may not wait (a sidekick's), so the session pauses.
fn stopped_by(class: ErrorClass) -> TurnOutcome {
    match class {
        ErrorClass::RateLimited { .. } => TurnOutcome::Paused { class },
        c if retry_action(&c) == RetryAction::Pause => TurnOutcome::Paused { class: c },
        c => TurnOutcome::Failed { class: c },
    }
}

fn text(s: String) -> ContentBlock {
    ContentBlock::Text {
        text: s,
        extra: Map::new(),
    }
}

/// Only a continuation can end in assistant replies. Such a run must stay
/// entirely in the tail, including any calls awaiting the continuation.
pub(crate) fn safe_cut(history: &[impl Borrow<Message>], n: usize) -> bool {
    n > 0
        && history.split_at_checked(n).is_some_and(|(prefix, tail)| {
            complete_rounds(prefix, false) && complete_rounds(tail, true)
        })
}

/// Calls from consecutive replies form one batch. Only the following user
/// message can close it, even if individual results are already in the log.
fn complete_rounds(history: &[impl Borrow<Message>], continuation: bool) -> bool {
    let mut open = Vec::new();
    for message in history {
        let message = message.borrow();
        if message.role == Role::Assistant {
            for block in &message.content {
                if let ContentBlock::ToolUse { id, .. } = block {
                    open.push(id);
                }
            }
            continue;
        }
        if message.role == Role::User {
            for block in &message.content {
                if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                    let Some(i) = open.iter().position(|&id| id == tool_use_id) else {
                        return false;
                    };
                    open.swap_remove(i);
                }
            }
        }
        if !open.is_empty() {
            return false;
        }
    }
    continuation
        || history
            .last()
            .is_none_or(|m| m.borrow().role != Role::Assistant)
}

/// Whether a request with this flushed history starts a turn. `spoke` says that the last
/// user message carries text a person typed; the history cannot tell that text from the
/// program's own.
///
/// A turn starts when the person speaks: every tool call of the last assistant message,
/// and of the assistant messages that run up to it with no other between them, has its
/// result, and the last message, system notes aside, is a user message with the
/// person's text. So it does after a tool round cut short by an interrupt or a resume,
/// and not between tool rounds, where the last message holds only results and the
/// program's text. A user message with no result since the last assistant message is a
/// start whoever wrote it: a runtime event after a reply of text, or a summary. A reply
/// last, as a paused one leaves for its resend, is never a start.
fn at_turn_start(history: &[Message], spoke: bool) -> bool {
    let after = history
        .iter()
        .rposition(|m| m.role == Role::Assistant)
        .map_or(0, |i| i + 1);
    let tail = &history[after..];
    if after > 0 && tail.iter().all(|m| m.role != Role::User) {
        return false;
    }
    let results = tail
        .iter()
        .flat_map(|m| &m.content)
        .any(|b| matches!(b, ContentBlock::ToolResult { .. }));
    complete_rounds(history, false) && (spoke || !results)
}

pub(crate) fn has_tool_use(m: &Message) -> bool {
    m.content
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
}

/// The message's text blocks, joined by newlines.
fn message_text(m: &Message) -> String {
    let texts: Vec<&str> = m
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

fn millis(now: Instant, since: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(since).as_millis()).unwrap_or(u64::MAX)
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: Role, t: &str) -> Message {
        Message {
            role,
            content: vec![text(t.into())],
        }
    }

    mod compaction_log;
    mod skill_history;
    mod skill_shell;
    mod skills;
    mod task_role;
    mod task_skills;
    mod typed_skills;

    fn fixture(root: &Path) -> (SessionDeps, LeadConfig) {
        use crate::{DenyAll, FakeProvider};
        use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
        use fusor_provider::retry::FakeClock;

        let deps = SessionDeps {
            provider: Arc::new(FakeProvider::default()),
            tools: ToolRegistry::m0_default(),
            policy: Policy::new(
                fusor_policy::PermissionMode::Default,
                true,
                root,
                root,
                root,
            ),
            store: Arc::new(SessionStore::open(&root.join("store")).unwrap()),
            prices: load_price_table(BUILTIN_PRICES, None).unwrap(),
            instructions: vec![],
            on_demand: None,
            groups: Arc::new(ProcessGroups::new()),
            clock: Arc::new(FakeClock::new()),
            cwd: root.into(),
            project_root: root.into(),
            session: None,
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
        let cfg = LeadConfig {
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-opus-5-5".into(),
            },
            effort: Effort::Medium,
            max_tokens: 4096,
            cache_intent: CacheIntent::Long,
            max_turns: None,
            budget_usd: None,
            retry: RetryPolicy::default(),
            cap_chars: 30_000,
            final_tool: None,
            role: AgentRole::Lead,
            delegation: false,
            compact_at: None,
            compact_background: true,
        };
        (deps, cfg)
    }

    fn wrapped_grant_details(scope: GrantScope, ask_timeout: bool, line: &str) -> ApprovalDetails {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (mut deps, mut cfg) = fixture(&root);
        deps.policy.unattended = false;
        deps.task = Some(TaskId(1));
        cfg.role = AgentRole::Sidekick;
        deps.overlay.add_exact("make lint", scope).unwrap();
        if ask_timeout {
            deps.policy.ask.push(skills::rule(&root, "Bash(timeout *)"));
        }
        let session = Session::new(deps, cfg).unwrap();
        let (policy, allowed) = session.call_policies();
        let call = ToolCall {
            tool: "Bash",
            input: &serde_json::json!({"command":line}),
            cwd: &root,
        };
        let Decision::Ask { reason, .. } = evaluate(&allowed, &call) else {
            panic!("touch marker should ask")
        };
        let details = session.approval_details(&policy, &allowed, &call, &reason);
        assert_eq!(session.overlay.grants().len(), 1);
        details
    }

    #[test]
    fn an_existing_wrapped_grant_leaves_both_scopes_for_the_next_command() {
        use crate::ApprovalCoverage;
        let line = "timeout 10 make lint && touch marker";
        let details = wrapped_grant_details(GrantScope::Task(TaskId(1)), false, line);
        assert_eq!(
            details.coverage,
            ApprovalCoverage::Partial {
                covered: vec!["make lint".into(), "touch".into()],
                still_ask: vec![],
            }
        );
        assert!(!details.session_only);
    }

    #[test]
    fn the_task_scope_warns_when_only_the_session_holds_the_stripped_rule() {
        let line = "timeout 10 make lint && touch marker";
        let details = wrapped_grant_details(GrantScope::Session, true, line);
        assert!(!details.session_only);
        assert_eq!(details.coverage, crate::ApprovalCoverage::Stripped);
    }

    #[test]
    fn an_unnamed_task_choice_keeps_the_session_wrapper_warning() {
        let line = "echo 'a|b' && timeout 10 make lint && touch marker";
        let details = wrapped_grant_details(GrantScope::Task(TaskId(1)), false, line);
        assert!(!details.session_only);
        assert_eq!(details.coverage, crate::ApprovalCoverage::Stripped);
    }

    #[tokio::test]
    async fn preparing_leaves_history_untouched() {
        use crate::{FakeProvider, ScriptedTurn};

        struct Plan(Mutex<Option<String>>);
        impl Compactor for Plan {
            fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
                Ok(vec![text(
                    guard(&self.0).take().expect("read the plan once"),
                )])
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let plan = Arc::new(Plan(Mutex::new(Some("old plan".into()))));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let usage = Usage {
            input: 400,
            output: 20,
            ..Usage::default()
        };
        let fake = Arc::new(FakeProvider::new(vec![Ok(ScriptedTurn {
            message: msg(Role::Assistant, "  summary  "),
            usage,
            stop: StopReason::EndTurn,
        })]));
        let (mut deps, cfg) = fixture(root);
        deps.provider = fake.clone();
        deps.live = Some(tx);
        deps.compactor = Some(plan.clone());
        let mut s = Session::new(deps, cfg).unwrap();
        s.history = vec![
            msg(Role::User, "first"),
            msg(Role::System, "rule"),
            msg(Role::Assistant, "answer"),
            msg(Role::User, "next"),
            msg(Role::System, "later"),
        ];
        s.origins = vec![None, None, Some(Destination::of(&s.cfg.model)), None, None];
        s.placed = vec![(1, "rule".into()), (4, "later".into())];
        s.spoke = true;
        s.prompt_tokens = 300;
        s.turns = 1;
        s.last_ok = 2;
        s.publish_size();
        let before = (
            s.history.clone(),
            s.origins.clone(),
            s.placed.clone(),
            s.switch.size(),
        );
        let Preparation::Ready(prepared) = s
            .prepare(CompactionReason::Overflow, 2, true)
            .await
            .unwrap()
        else {
            panic!("expected an accepted summary");
        };
        assert_eq!(s.history, before.0);
        assert_eq!(s.origins, before.1);
        assert_eq!(s.placed, before.2);
        assert_eq!(s.switch.size(), before.3);
        assert_eq!((s.prompt_tokens, s.last_ok, s.turns), (300, 2, 1));
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(
            rx.try_recv().unwrap(),
            LiveEvent::CompactionStarted {
                reason: CompactionReason::Overflow
            }
        );
        assert!(
            rx.try_recv().is_err(),
            "a summary never publishes a turn or context"
        );
        let cost = turn_cost(&s.price, &usage);
        assert_eq!(s.meter.totals(), (cost, false, Some(usage)));
        assert_eq!(s.spend, cost);
        let log = s.store.read_log(s.id()).unwrap();
        assert_eq!(log.len(), 3);
        assert!(matches!(
            log[1].event,
            LogEvent::CompactionStarted { messages: 2, .. }
        ));
        assert!(matches!(log[2].event, LogEvent::ModelTurn { cost_usd, .. } if cost_usd == cost));
        assert_eq!(
            guard(&plan.0).replace("new plan".into()).as_deref(),
            Some("old plan")
        );
        assert_eq!(s.install(prepared, None).unwrap(), Compacted::Accepted);
        assert!(guard(&plan.0).is_none());
        assert_eq!(
            s.history[0].content,
            [
                text("<fusor_summary>\nsummary\n</fusor_summary>".into()),
                text("new plan".into()),
                text("rule".into()),
                text(CONTINUE.into()),
            ]
        );
        assert_eq!(s.history[1..], before.0[2..]);
        assert_eq!(s.origins[1..], before.1[2..]);
        assert!(s.spoke);
        assert_eq!(s.placed, [(0, "rule".into()), (3, "later".into())]);
        assert_eq!((s.prompt_tokens, s.last_ok, s.turns), (0, 0, 1));
        let whole = size::tokens(s.prefix_len + size::message_bytes(&s.history));
        assert_eq!(s.switch.size(), whole);
        assert_eq!(
            rx.try_recv().unwrap(),
            LiveEvent::Context(ContextReading {
                tokens: whole,
                estimated: true,
            })
        );
        assert_eq!(s.meter.spent(), cost);
        assert!(matches!(
            s.store.read_log(s.id()).unwrap()[3].event,
            LogEvent::HistoryReplaced { messages: 2, .. }
        ));
    }

    #[tokio::test]
    async fn serial_install_checks_the_cut_but_commits_through_a_late_interrupt() {
        use crate::{FakeProvider, ScriptedTurn};
        struct Interrupt(CancellationToken);
        impl Compactor for Interrupt {
            fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
                self.0.cancel();
                Ok(vec![])
            }
        }
        for unsafe_cut in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (mut deps, cfg) = fixture(dir.path());
            deps.provider = Arc::new(FakeProvider::new(vec![Ok(ScriptedTurn {
                message: msg(Role::Assistant, "short"),
                usage: Usage {
                    input: 500,
                    output: 10,
                    ..Usage::default()
                },
                stop: StopReason::EndTurn,
            })]));
            let mut s = Session::new(deps, cfg).unwrap();
            s.push_history(msg(Role::User, "original"), &[0], vec![])
                .unwrap();
            let Preparation::Ready(prepared) = s
                .prepare(CompactionReason::Threshold, 1, true)
                .await
                .unwrap()
            else {
                panic!("summary refused")
            };
            if unsafe_cut {
                // A result without its matching call makes the tail unsafe.
                s.history.push(Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: "unknown".into(),
                        content: "result".into(),
                        is_error: false,
                        extra: Map::new(),
                    }],
                });
                s.origins.push(None);
            } else {
                s.compactor = Some(Arc::new(Interrupt(s.turn.clone())));
            }
            let before = s.history.clone();
            let outcome = s.install(prepared, None).unwrap();
            let log = s.store.read_log(s.id()).unwrap();
            if unsafe_cut {
                assert_eq!(outcome, Compacted::Rejected);
                assert_eq!(s.history, before);
                assert!(
                    matches!(log.last().unwrap().event, LogEvent::CompactionClosed {
                    id, disposition: CompactionDisposition::Rejected, ..
                } if id == log[2].seq)
                );
            } else {
                assert!(s.turn.is_cancelled());
                assert_eq!(outcome, Compacted::Accepted);
                assert!(
                    matches!(&log.last().unwrap().event, LogEvent::HistoryReplaced {
                    id: Some(id), message, ..
                } if *id == log[2].seq && message == &s.history[0])
                );
            }
            assert!(s.spend > Decimal::ZERO);
        }
    }

    #[tokio::test]
    async fn an_interrupted_ready_install_keeps_the_summary_without_a_failure_notice() {
        use crate::{FakeProvider, ScriptedTurn};
        struct Interrupt(CancellationToken);
        impl Compactor for Interrupt {
            fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
                self.0.cancel();
                Ok(vec![])
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, mut cfg) = fixture(dir.path());
        cfg.compact_at = Some(100_000);
        let (tx, mut rx) = mpsc::unbounded_channel();
        deps.live = Some(tx);
        let provider = Arc::new(FakeProvider::new(vec![Ok(ScriptedTurn {
            message: msg(Role::Assistant, "paid"),
            usage: Usage {
                input: 90_000,
                output: 10,
                ..Usage::default()
            },
            stop: StopReason::EndTurn,
        })]));
        deps.provider = provider.clone();
        let mut s = Session::new(deps, cfg).unwrap();
        s.push_history(msg(Role::User, "original"), &[0], vec![])
            .unwrap();
        s.last_ok = 1;
        s.prompt_tokens = 90_000;
        s.background.last_input = Some(s.source());
        s.speculate().unwrap();
        s.collect(None).await.unwrap();
        let paid = s.spend;
        // A later successful input belongs to the same history until installation.
        s.push_history(msg(Role::User, "next"), &[0], vec![])
            .unwrap();
        s.last_ok = 2;
        s.background.last_input = Some(s.source());
        s.compactor = Some(Arc::new(Interrupt(s.turn.clone())));
        assert_eq!(s.automatic().await.unwrap(), Compacted::Interrupted);
        assert_eq!(
            s.history,
            [msg(Role::User, "original"), msg(Role::User, "next")]
        );
        assert!(s.background.attempted);
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(event, LiveEvent::CompactionDone { .. }));
        }
        s.arm(&CancellationToken::new());
        s.push_history(msg(Role::User, "replacement"), &[0], vec![])
            .unwrap();
        assert_eq!(s.automatic().await.unwrap(), Compacted::Accepted);
        assert_eq!(
            s.history[1..],
            [msg(Role::User, "next"), msg(Role::User, "replacement")]
        );
        // A commit consumes the only job and retires even that later input.
        assert!(!s.background.attempted);
        assert!(s.background.last_input.is_none());
        let installed = s.history.clone();
        assert_ne!(s.automatic().await.unwrap(), Compacted::Accepted);
        assert_eq!(s.history, installed);
        assert_eq!(provider.requests().len(), 1);
        assert_eq!(s.spend, paid);
    }

    #[test]
    fn only_complete_tool_rounds_can_be_cut() {
        let call = |id: &str| ContentBlock::ToolUse {
            id: id.into(),
            name: "Read".into(),
            input: Value::Null,
            extra: Map::new(),
        };
        let result = |id: &str| ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: "done".into(),
            is_error: false,
            extra: Map::new(),
        };
        let mut history = vec![
            msg(Role::User, "go"),
            Message {
                role: Role::Assistant,
                content: vec![call("first")],
            },
            Message {
                role: Role::Assistant,
                content: vec![call("second")],
            },
            Message {
                role: Role::User,
                content: vec![result("second")],
            },
        ];
        // A logged result alone cannot close the batch. Neither end of a cut is safe.
        assert!(!safe_cut(&history, 1));
        assert!(!safe_cut(&history, 4));
        history[3].content.push(result("first"));
        assert!(safe_cut(&history, 1));
        assert!(!safe_cut(&history, 2));
        assert!(!safe_cut(&history, 3));
        assert!(safe_cut(&history, 4));
        assert!(!at_turn_start(&history, false));
        assert!(at_turn_start(&history, true));
        // A continuation may carry the whole run, with all calls still open.
        assert!(safe_cut(&history[..3], 1));
        assert!(!safe_cut(&history[..3], 2));
        assert!(!safe_cut(&history[..3], 3));
    }

    #[test]
    fn a_history_and_origins_of_different_lengths_fail_the_request() {
        for n in [0, 1, 7] {
            assert_eq!(attributed(n, n), Ok(()));
        }
        for (messages, origins) in [(3, 2), (2, 3), (1, 0), (0, 1)] {
            let e = attributed(messages, origins).unwrap_err();
            assert_eq!(e.class, ErrorClass::Invalid);
            assert!(e.message.starts_with("internal error: "), "{e}");
            // Not sent again, and the session ends: it does not pause to try later.
            assert_eq!(retry_action(&e.class), RetryAction::Fail);
            assert_eq!(
                stopped_by(e.class),
                TurnOutcome::Failed {
                    class: ErrorClass::Invalid
                }
            );
        }
    }

    #[test]
    fn a_turn_starts_only_where_no_tool_call_is_open() {
        // `said`: the last user message carries text a person typed (`spoke`).
        let (said, quiet) = (true, false);
        let user = || msg(Role::User, "go on");
        let reply = || msg(Role::Assistant, "one");
        let files = || msg(Role::System, "files");
        let summary = || msg(Role::User, "<fusor_summary>earlier</fusor_summary>");
        let result = |id: &str, content: &str| ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: content.into(),
            is_error: true,
            extra: Map::new(),
        };
        let call = |ids: &[&str]| Message {
            role: Role::Assistant,
            content: ids
                .iter()
                .map(|id| ContentBlock::ToolUse {
                    id: (*id).into(),
                    name: "Read".into(),
                    input: serde_json::json!({"file_path": "f.txt"}),
                    extra: Map::new(),
                })
                .collect(),
        };
        let results = |ids: &[&str]| Message {
            role: Role::User,
            content: ids.iter().map(|id| result(id, "interrupted")).collect(),
        };
        let with = |mut m: Message, t: &str| {
            m.content.push(text(t.into()));
            m
        };

        // Before any reply: the person's prompt, a sidekick's brief, or an old log's.
        assert!(at_turn_start(&[], quiet));
        assert!(at_turn_start(&[user()], said));
        assert!(at_turn_start(&[user()], quiet));
        // After a reply of text: the person's next message, or the runtime's next event.
        assert!(at_turn_start(&[user(), reply(), user()], said));
        assert!(at_turn_start(&[user(), reply(), user()], quiet));
        // A summary: alone, as a requested or threshold compaction leaves it, or before the
        // tail an overflow compaction kept, which ends as the refused request did.
        assert!(at_turn_start(&[summary()], quiet));
        assert!(at_turn_start(&[summary(), reply(), user()], said));
        assert!(at_turn_start(&[summary(), reply(), user()], quiet));
        assert!(!at_turn_start(
            &[summary(), call(&["r"]), results(&["r"])],
            quiet
        ));
        // A system note after the last user message changes nothing.
        assert!(at_turn_start(&[user(), files()], said));
        assert!(at_turn_start(&[user(), reply(), user(), files()], quiet));
        assert!(!at_turn_start(
            &[call(&["r"]), results(&["r"]), files()],
            quiet
        ));
        assert!(at_turn_start(
            &[call(&["r"]), with(results(&["r"]), "go on"), files()],
            said
        ));
        // A reply last: a paused turn's resend, or a reply whose calls have no answer yet.
        assert!(!at_turn_start(&[user(), reply()], said));
        assert!(!at_turn_start(&[user(), call(&["r"])], said));

        // Between tool rounds: results alone, real or synthetic, and results with text the
        // program wrote after them (a runtime event, a loaded instruction file).
        assert!(!at_turn_start(&[call(&["r"]), results(&["r"])], quiet));
        assert!(!at_turn_start(
            &[
                call(&["r"]),
                with(results(&["r"]), "<event>task done</event>")
            ],
            quiet
        ));
        // The same, then a separate message of program text: a runtime event after an
        // interrupt.
        assert!(!at_turn_start(
            &[call(&["r"]), results(&["r"]), msg(Role::User, "<event/>")],
            quiet
        ));
        // The person speaks after the round: in the message of its results (typed while
        // the lead worked, or after an interrupt during the calls), or in the next one
        // (after an interrupt of the request that carried them, or a resume).
        assert!(at_turn_start(
            &[call(&["r"]), with(results(&["r"]), "go on")],
            said
        ));
        assert!(at_turn_start(
            &[call(&["r"]), results(&["r"]), user()],
            said
        ));
        assert!(at_turn_start(
            &[call(&["r"]), results(&["r"]), reply(), user()],
            quiet
        ));
        // Never with a call open, whoever spoke.
        assert!(!at_turn_start(
            &[call(&["r", "s"]), results(&["r"]), user()],
            said
        ));
        assert!(!at_turn_start(&[call(&["r"]), user()], said));
        // Nor when a reply follows the one that made the call, as after a paused reply:
        // the call is open until its result comes, wherever it then comes.
        assert!(!at_turn_start(
            &[user(), call(&["r"]), reply(), user()],
            said
        ));
        assert!(!at_turn_start(
            &[user(), call(&["r"]), reply(), user()],
            quiet
        ));
        assert!(at_turn_start(
            &[
                user(),
                call(&["r"]),
                reply(),
                with(results(&["r"]), "go on")
            ],
            said
        ));
        assert!(at_turn_start(
            &[call(&["r", "s"]), results(&["r", "s"]), user()],
            said
        ));
    }

    #[test]
    fn refusal_is_worded_by_its_source() {
        let c = || Some("too broad".to_owned());
        assert_eq!(
            refusal(AnswerSource::Reviewer, c()),
            "denied by the reviewer: too broad; do not retry this command"
        );
        assert_eq!(
            refusal(AnswerSource::UpFront, None),
            "denied up front; do not retry this command"
        );
        assert_eq!(
            refusal(AnswerSource::User, None),
            "denied by the user; do not retry this command"
        );
        assert_eq!(
            refusal(AnswerSource::Unavailable, c()),
            "not run: nobody can approve this now; do not retry this command"
        );
        // `fusor stats` reads every refusal back as one.
        for source in [
            AnswerSource::User,
            AnswerSource::Reviewer,
            AnswerSource::UpFront,
            AnswerSource::Unavailable,
        ] {
            assert!(refused(&refusal(source, c())), "{source:?}");
            assert!(refused(&refusal(source, None)), "{source:?}");
        }
        assert!(!refused("old_string not found"));
        assert!(!refused("denied by the userland tool"));
    }

    #[test]
    fn system_message_never_follows_an_assistant_turn() {
        // After a user message: a system message of its own.
        let mut outbox = Vec::new();
        let history = vec![
            msg(Role::User, "go"),
            msg(Role::Assistant, "a"),
            msg(Role::User, "r"),
        ];
        let m = place_system(&history, &mut outbox, vec![text("files".into())]);
        assert_eq!(m, Some(msg(Role::System, "files")));
        assert!(outbox.is_empty());

        // After an assistant turn: the text joins the next user message instead.
        let history = vec![msg(Role::User, "go"), msg(Role::Assistant, "a")];
        outbox.push(text("event".into()));
        let m = place_system(&history, &mut outbox, vec![text("files".into())]);
        assert_eq!(m, None);
        assert_eq!(outbox, vec![text("event".into()), text("files".into())]);

        // With nothing in history, never a system message either.
        let mut outbox = Vec::new();
        assert_eq!(place_system(&[], &mut outbox, vec![text("f".into())]), None);
        assert_eq!(outbox, vec![text("f".into())]);
    }
}
