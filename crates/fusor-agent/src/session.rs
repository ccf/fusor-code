//! The lead session: the model loop, tool calls through the policy, logging and limits.

use std::fmt;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use fusor_config::{InstructionFile, OnDemand, ParseReport, StdFs};
use fusor_policy::{Policy, ToolCall, evaluate};
use fusor_protocol::{
    AgentRole, CacheTtl, ContentBlock, Decision, Effort, ErrorClass, LogEvent, Message, ModelRef,
    RequestMeta, Role, SessionMeta, SessionOutcome, StopReason, ToolSpec, Usage,
};
use fusor_provider::anthropic::{INVALID_JSON_KEY, prefix_bytes};
use fusor_provider::errors::{RetryAction, retry_action};
use fusor_provider::pricing::{ModelPrice, PriceError, PriceTable, turn_cost};
use fusor_provider::retry::{Clock, RetryPolicy, with_retries};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent, SystemBlock};
use fusor_store::{LiveLock, SessionId, SessionStore, StoreError};
use fusor_tools::{Captured, ProcessGroups, ToolCtx, ToolOutput, ToolRegistry, cap_output};
use futures::StreamExt;
use rust_decimal::Decimal;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::prompt::{env_facts, instruction_text, system_prompt};

/// The tools whose `file_path` or `path` input brings in on-demand instruction files.
const FILE_TOOLS: [&str; 5] = ["Read", "Write", "Edit", "Glob", "Grep"];

/// The lead's model and limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadConfig {
    pub model: ModelRef,
    pub effort: Effort,
    pub max_tokens: u32,
    pub cache_ttl: CacheTtl,
    /// The most model turns in the session.
    pub max_turns: Option<u32>,
    /// The session stops before a request once its spend reaches this.
    pub budget_usd: Option<Decimal>,
    pub retry: RetryPolicy,
    /// The most characters one tool result holds.
    pub cap_chars: usize,
}

impl LeadConfig {
    /// The `max_tokens` the lead sends.
    pub const DEFAULT_MAX_TOKENS: u32 = 64_000;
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
        }
    }
}

/// What a session is built from.
///
/// `on_demand` is `Some` only when the project root is trusted; with `None`, nested
/// instruction files never load. `cwd` and `project_root` are in the same lexical form as
/// the `ConfigPaths` that `on_demand` was built from.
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
}

#[derive(Debug)]
pub enum SessionError {
    Store(StoreError),
    Price(PriceError),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => e.fmt(f),
            Self::Price(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            Self::Price(e) => Some(e),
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

/// A lead session. It holds the session's live lock until it and every tool context drop.
pub struct Session {
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    policy: Policy,
    store: Arc<SessionStore>,
    price: ModelPrice,
    on_demand: Option<OnDemand>,
    fs: StdFs,
    groups: Arc<ProcessGroups>,
    clock: Arc<dyn Clock>,
    cwd: PathBuf,
    cfg: LeadConfig,
    lock: Arc<LiveLock>,
    ctx: ToolCtx,
    system: Vec<SystemBlock>,
    specs: Vec<ToolSpec>,
    history: Vec<Message>,
    /// Every billed attempt so far, failed ones included, in USD.
    spend: Decimal,
    /// Model turns that completed.
    turns: u32,
    /// Whether `run` has been called.
    ran: bool,
}

impl Session {
    /// Creates the session in the store and logs `SessionStarted`. Errors before writing
    /// anything if the model has no price.
    pub fn new(deps: SessionDeps, cfg: LeadConfig) -> Result<Self, SessionError> {
        let price = deps.prices.require(&cfg.model.model)?.clone();
        let meta = SessionMeta {
            created_at: deps.clock.utc_now(),
            cwd: deps.cwd.clone(),
            project_root: deps.project_root.clone(),
            model: cfg.model.clone(),
            effort: cfg.effort,
            cache_ttl: cfg.cache_ttl,
            unattended: deps.policy.unattended,
            fusor_version: env!("CARGO_PKG_VERSION").to_owned(),
            parent: None,
            role: AgentRole::Lead,
            approve_exec_config: false,
        };
        let (_, lock) = deps.store.create_session(&meta)?;
        let lock = Arc::new(lock);
        let ctx = ToolCtx::new(
            deps.project_root.clone(),
            deps.policy.home.clone(),
            deps.policy.fusor_dir.clone(),
            deps.store.clone(),
            lock.clone(),
            CancellationToken::new(),
        )
        .with_groups(deps.groups.clone())
        .with_cap_chars(cfg.cap_chars);
        *guard(&ctx.cwd) = deps.cwd.clone();
        deps.store
            .append(&lock, &LogEvent::SessionStarted { meta })?;
        Ok(Self {
            system: system_prompt(&deps.instructions),
            specs: deps.tools.specs(),
            provider: deps.provider,
            tools: deps.tools,
            policy: deps.policy,
            store: deps.store,
            price,
            on_demand: deps.on_demand,
            // `vars()` panics on an entry that is not UTF-8; such entries are skipped, as
            // at launch.
            fs: StdFs::new(
                &std::env::vars_os()
                    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                    .collect(),
            ),
            groups: deps.groups,
            clock: deps.clock,
            cwd: deps.cwd,
            cfg,
            lock,
            ctx,
            history: Vec::new(),
            spend: Decimal::ZERO,
            turns: 0,
            ran: false,
        })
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

    /// The session's spend so far in USD: the sum of every billed attempt's cost.
    pub fn spend_usd(&self) -> Decimal {
        self.spend
    }

    /// Runs `prompt` until the model ends its turn or a limit, error or `cancel` stops it.
    /// Every exit kills the session's remaining commands and logs `SessionEnded`.
    ///
    /// A session runs once in M0: a second call returns `Failed { class: Invalid }` without
    /// sending a request or logging anything.
    pub async fn run(&mut self, prompt: String, cancel: CancellationToken) -> TurnOutcome {
        if self.ran {
            return TurnOutcome::Failed {
                class: ErrorClass::Invalid,
            };
        }
        self.ran = true;
        self.ctx.cancel = cancel.clone();
        let outcome = match self.drive(prompt, &cancel).await {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(error = %e, "writing the session log failed; ending the session");
                TurnOutcome::Failed {
                    class: ErrorClass::Invalid,
                }
            }
        };
        let groups = self.groups.clone();
        let _ = tokio::task::spawn_blocking(move || groups.kill_all()).await;
        let ended = LogEvent::SessionEnded {
            outcome: SessionOutcome::from(&outcome),
        };
        if let Err(e) = self.store.append(&self.lock, &ended) {
            tracing::error!(error = %e, "logging the end of the session failed");
        }
        outcome
    }

    async fn drive(
        &mut self,
        prompt: String,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome, StoreError> {
        let mut content = Vec::new();
        if self.history.is_empty() {
            content.push(text(env_facts(&self.cwd, self.clock.utc_now())));
        }
        content.push(text(prompt));
        self.push_history(Message {
            role: Role::User,
            content,
        })?;

        loop {
            if cancel.is_cancelled() {
                return Ok(TurnOutcome::Interrupted);
            }
            if self.cfg.max_turns.is_some_and(|max| self.turns >= max) {
                return Ok(TurnOutcome::MaxTurns);
            }
            if self.cfg.budget_usd.is_some_and(|b| self.spend >= b) {
                return Ok(TurnOutcome::BudgetReached);
            }

            let req = ModelRequest {
                model: self.cfg.model.model.clone(),
                system: self.system.clone(),
                messages: self.history.clone(),
                tools: self.specs.clone(),
                max_tokens: self.cfg.max_tokens,
                effort: self.cfg.effort,
                cache_ttl: self.cfg.cache_ttl,
            };
            let started = self.clock.now();
            // Each failed attempt is logged and its billed usage charged here, once; the
            // error `with_retries` finally returns is one of them and is not charged again.
            // Retries stop once the spend reaches the budget or a log write fails.
            let mut halted = None;
            let sent = {
                let (store, lock, price, spend) =
                    (&self.store, &self.lock, &self.price, &mut self.spend);
                let budget = self.cfg.budget_usd;
                let on_attempt = |e: &ProviderError, attempt: u32| {
                    if let Some(u) = &e.usage {
                        *spend += turn_cost(price, u);
                    }
                    let ev = LogEvent::ProviderError {
                        class: e.class.clone(),
                        attempt,
                        usage: e.usage,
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
                    if retries && budget.is_some_and(|b| *spend >= b) {
                        halted = Some(Halt::Budget);
                        return ControlFlow::Break(());
                    }
                    ControlFlow::Continue(())
                };
                let provider = self.provider.as_ref();
                let send = with_retries(&self.cfg.retry, self.clock.as_ref(), on_attempt, || {
                    stream_turn(provider, &req)
                });
                // A cancel mid-stream drops the attempt, and with it the usage billed so far:
                // the provider reports usage only when a stream ends or fails. Fixed when it
                // exposes running usage.
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    r = send => Some(r),
                }
            };
            let Some(sent) = sent else {
                return Ok(TurnOutcome::Interrupted);
            };
            let (stop, usage, message) = match (sent, halted) {
                (Ok(t), None) => t,
                (Ok((_, usage, _)), Some(Halt::Log(e))) => {
                    // Unreachable while a log failure breaks the retries, but a paid
                    // response is charged before the error ends the run.
                    self.spend += turn_cost(&self.price, &usage);
                    return Err(e);
                }
                (_, Some(Halt::Log(e))) => return Err(e),
                (Ok(t), Some(Halt::Budget)) => t,
                (Err(_), Some(Halt::Budget)) => return Ok(TurnOutcome::BudgetReached),
                (Err(e), None) => return Ok(stopped_by(e.class)),
            };
            let duration_ms = millis(self.clock.now(), started);

            // Charged before anything below can fail, so a paid turn always counts.
            let cost = turn_cost(&self.price, &usage);
            self.spend += cost;
            self.turns += 1;
            let prefix = self.store.put_blob(&self.lock, &prefix_bytes(&req))?;
            self.history.push(message.clone());
            self.log(&LogEvent::ModelTurn {
                model: req.model,
                request: RequestMeta {
                    effort: req.effort,
                    cache_ttl: req.cache_ttl,
                    max_tokens: req.max_tokens,
                    prefix,
                    message_count: u32::try_from(req.messages.len()).unwrap_or(u32::MAX),
                },
                message: message.clone(),
                usage,
                cost_usd: cost,
                stop: stop.clone(),
                duration_ms,
            })?;

            let cut_off = match stop {
                StopReason::EndTurn => {
                    return Ok(TurnOutcome::Completed {
                        text: message_text(&message),
                    });
                }
                StopReason::Refusal => return Ok(TurnOutcome::Refused),
                // Resend: the paused message is already in history.
                StopReason::PauseTurn => continue,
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
            if self.answer_tools(&message, cut_off, cancel).await? {
                return Ok(TurnOutcome::Interrupted);
            }
        }
    }

    /// Answers every tool call in `message` in one user message, followed by any instruction
    /// files the calls brought in as a system message. Calls in a message cut off by
    /// `max_tokens` do not run: a call the limit cut off (the message's last block, or one
    /// whose input did not parse) is told to split the work, and every other call to send
    /// again. Returns whether `cancel` fired; calls not yet run then get an
    /// error result, so history stays well formed.
    async fn answer_tools(
        &mut self,
        message: &Message,
        cut_off: bool,
        cancel: &CancellationToken,
    ) -> Result<bool, StoreError> {
        let mut results = Vec::new();
        let mut touched = Vec::new();
        let mut interrupted = false;
        let last_block = message.content.len().checked_sub(1);
        for (i, block) in message.content.iter().enumerate() {
            let ContentBlock::ToolUse {
                id, name, input, ..
            } = block
            else {
                continue;
            };
            let started = self.clock.now();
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
                            touched.push(guard(&self.ctx.cwd).join(p));
                        }
                        out
                    }
                    None => {
                        interrupted = true;
                        ToolOutput::error("interrupted by the user; the call was stopped")
                    }
                }
            };
            self.log(&LogEvent::ToolResult {
                id: id.clone(),
                content: out.content.clone(),
                pointer: out.pointer.clone(),
                is_error: out.is_error,
                duration_ms: millis(self.clock.now(), started),
            })?;
            results.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: out.content,
                is_error: out.is_error,
                extra: Map::new(),
            });
        }
        self.push_history(Message {
            role: Role::User,
            content: results,
        })?;

        let mut files = Vec::new();
        if let Some(od) = &mut self.on_demand {
            for p in &touched {
                // A searched directory brings in its own instruction files too.
                files.extend(od.on_path(p, &self.fs));
            }
        }
        if !files.is_empty() {
            let body: Vec<String> = files.iter().map(instruction_text).collect();
            self.push_history(Message {
                role: Role::System,
                content: vec![text(body.join("\n\n"))],
            })?;
        }
        Ok(interrupted)
    }

    /// Decides and runs one tool call, logging the decision. `None` if `cancel` fired while
    /// it ran.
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

        let cwd = guard(&self.ctx.cwd).clone();
        let decision = evaluate(
            &self.policy,
            &ToolCall {
                tool: name,
                input,
                cwd: &cwd,
            },
        );
        self.log_call(id, name, input, decision.clone())?;
        let reason = match decision {
            Decision::Allow => None,
            Decision::Ask { reason } | Decision::Deny { reason } => Some(reason),
        };
        if let Some(reason) = reason {
            return Ok(Some(ToolOutput::error(format!(
                "permission denied: {reason}"
            ))));
        }
        let Some(tool) = self.tools.get(name) else {
            return Ok(Some(ToolOutput::error(format!(
                "there is no tool named {name}"
            ))));
        };
        let out = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(None),
            out = tool.call(input.clone(), &self.ctx) => out,
        };
        if out.pointer.is_some() {
            return Ok(Some(out));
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
        Ok(Some(capped))
    }

    fn log_call(
        &self,
        id: &str,
        name: &str,
        input: &Value,
        decision: Decision,
    ) -> Result<(), StoreError> {
        self.log(&LogEvent::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            input: input.clone(),
            decision,
        })
    }

    /// Logs `message` as sent, then appends it to history.
    fn push_history(&mut self, message: Message) -> Result<(), StoreError> {
        self.log(&LogEvent::HistoryMessage {
            message: message.clone(),
        })?;
        self.history.push(message);
        Ok(())
    }

    fn log(&self, ev: &LogEvent) -> Result<(), StoreError> {
        self.store.append(&self.lock, ev).map(|_| ())
    }
}

/// Why the loop stopped retrying a request early.
enum Halt {
    /// The spend reached the budget.
    Budget,
    /// Logging an attempt failed.
    Log(StoreError),
}

/// Streams one response to its end: its stop reason, usage and whole message.
async fn stream_turn(
    provider: &dyn Provider,
    req: &ModelRequest,
) -> Result<(StopReason, Usage, Message), ProviderError> {
    let mut events = provider.stream(req).await?;
    // Tool calls run only from the finished message: a retried stream yields its completed
    // blocks again.
    while let Some(ev) = events.next().await {
        if let StreamEvent::Done {
            stop,
            usage,
            message,
        } = ev?
        {
            return Ok((stop, usage, message));
        }
    }
    Err(ProviderError {
        class: ErrorClass::Dropped,
        status: None,
        message: "the response stream ended before the message finished".into(),
        usage: None,
    })
}

/// The outcome for an error `with_retries` gave up on. Any rate limit it returns waited
/// past its budget, so the session pauses.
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

fn has_tool_use(m: &Message) -> bool {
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
