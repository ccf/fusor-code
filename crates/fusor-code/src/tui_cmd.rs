//! `fusor` with no prompt: the interactive chat with the lead, in this terminal, delegating
//! to sidekicks unless `--no-delegate` says not to. `--continue`, `--resume` and `/resume`
//! reopen an earlier lead session of this folder instead of starting one.

use std::io::IsTerminal;
use std::time::Duration;

use fusor_provider::pricing::PriceTable;
use fusor_store::{SessionId, SessionStore};
use fusor_tui::{Resumed, TuiLaunch, TuiText};
use rust_decimal::Decimal;

use crate::headless::{self, RunArgs};
use crate::launch::{self, LaunchMode};
use crate::stats::Summary;
use crate::{Launch as Process, exit, output, stats};

/// Which session the chat runs in.
#[derive(Clone, Copy)]
enum Target {
    /// A new one: at launch, or after `/clear` (Ruling T12).
    New,
    /// This folder's latest lead session (`--continue`).
    Latest,
    /// One the person picks from this folder's sessions (`--resume`, `/resume`).
    Pick,
    Id(SessionId),
}

/// Runs the chat. Without a terminal on stdin and stdout there is nobody to chat with, so it
/// prints the usage instead (Ruling T14).
pub fn run(args: RunArgs) -> u8 {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        eprintln!(
            "fusor: the interactive session needs a terminal. To run one prompt without one, \
             use `fusor -p PROMPT --land in-place` (or `--land hold`)."
        );
        return exit::USAGE;
    }
    if args.land.is_some() {
        eprintln!("fusor: --land is for -p; the interactive session ignores it");
    }
    let mut target = match (&args.resume, args.continue_session) {
        (_, true) => Target::Latest,
        (Some(Some(id)), _) => match id.parse() {
            Ok(id) => Target::Id(id),
            Err(_) => {
                eprintln!("fusor: {id:?} is not a session id");
                return exit::USAGE;
            }
        },
        (Some(None), _) => Target::Pick,
        (None, _) => Target::New,
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fusor: cannot start the async runtime: {e}");
            return exit::FAILED;
        }
    };
    // `/clear` and `/resume` end a session and start the next one here, each with a fresh
    // launch.
    let code = loop {
        let resume = match find(target) {
            Ok(Some(id)) => Some(id),
            Ok(None) if matches!(target, Target::New) => None,
            // The picker was cancelled, or offered nothing.
            Ok(None) => break exit::OK,
            Err(code) => break code,
        };
        let (code, next) = rt.block_on(chat(&args, resume));
        match next {
            Some(next) => target = next,
            None => break code,
        }
    };
    rt.shutdown_timeout(Duration::from_secs(5));
    code
}

/// The session `target` names: `None` for a new one, or when the person cancels the picker.
fn find(target: Target) -> Result<Option<SessionId>, u8> {
    let (store, root) = match target {
        Target::New => return Ok(None),
        Target::Id(id) => return Ok(Some(id)),
        Target::Latest | Target::Pick => {
            let process = Process::here()?;
            let store = SessionStore::open(&process.paths.fusor_dir).map_err(|e| {
                eprintln!("fusor: {e}");
                exit::FAILED
            })?;
            (store, process.paths.project_root)
        }
    };
    if matches!(target, Target::Latest) {
        return match fusor_tui::resume::latest(&store, &root) {
            Some(id) => Ok(Some(id)),
            None => {
                eprintln!("fusor: no earlier session in this folder to continue");
                Err(exit::FAILED)
            }
        };
    }
    fusor_tui::resume::pick(fusor_tui::resume::choices(&store, &root)).map_err(|e| {
        eprintln!("fusor: cannot show the session picker: {e}");
        exit::FAILED
    })
}

/// One chat, new or resuming `resume`, to its end: its exit code, and the session to run
/// next when the person asked for `/clear` or `/resume`.
async fn chat(args: &RunArgs, resume: Option<SessionId>) -> (u8, Option<Target>) {
    let prepared = match resume {
        Some(id) => launch::prepare_resumed(args, id).await,
        None => launch::prepare(args, LaunchMode::Interactive).await,
    };
    let launch = match prepared {
        Ok(l) => l,
        Err(code) => return (code, None),
    };
    let (sup, store) = (launch.sup.clone(), launch.store.clone());
    // What a resumed session spent before, read before this launch adds to its log.
    let spent = match (launch.resumed, &launch.deps.session) {
        (true, Some(s)) => spent(&store, s.id(), &launch.deps.prices),
        _ => Decimal::ZERO,
    };
    let end = fusor_tui::run(TuiLaunch {
        deps: launch.deps,
        cfg: launch.cfg,
        requests: launch.requests,
        sup: launch.sup,
        cancel: launch.cancel,
        sidekick: launch.sidekick,
        text: TuiText {
            describe: output::describe,
            exit_code: |o| output::exit_code(o, None),
            stats: stats_text,
            cost: cost_text,
            destinations: headless::destinations,
            reconcile_notes: headless::reconcile_notes,
        },
        cache_tier: launch.cache_tier,
        resume: launch.resumed.then_some(Resumed {
            reconciled: launch.reconciled,
            spent,
        }),
    })
    .await;
    // What the end of the run left, once the terminal is back, as `-p` reports it.
    if let (Some(r), Some(sup)) = (&end.report, &sup) {
        for line in headless::end_notes(r, sup, &store) {
            eprintln!("fusor: {line}");
        }
    }
    let next = next(end.clear, end.resume);
    if matches!(next, Some(Target::New)) {
        eprintln!("fusor: cleared; starting a new session");
    }
    (end.code, next)
}

/// The session after one that ended: a new one after `/clear`, one the person picks after
/// `/resume`, or none.
fn next(clear: bool, resume: bool) -> Option<Target> {
    match (clear, resume) {
        (true, _) => Some(Target::New),
        (_, true) => Some(Target::Pick),
        _ => None,
    }
}

/// What session `id` has spent, its sidekicks included, as `/cost` counts it; zero when its
/// logs cannot be read or the spend is unknown.
fn spent(store: &SessionStore, id: &SessionId, prices: &PriceTable) -> Decimal {
    Summary::from_session(store, id, prices)
        .ok()
        .and_then(|s| s.total.cost_usd)
        .unwrap_or(Decimal::ZERO)
}

/// `/stats`: the session as `fusor stats` prints it.
fn stats_text(store: &SessionStore, id: &SessionId, prices: &PriceTable) -> String {
    match Summary::from_session(store, id, prices) {
        Ok(s) => stats::stats_text(id, &s, prices),
        Err(e) => format!("cannot read session {id}: {e}"),
    }
}

/// `/cost`: the session's cost per `provider:model`, as `-p`'s cost line has it.
fn cost_text(store: &SessionStore, id: &SessionId, prices: &PriceTable) -> String {
    match Summary::from_session(store, id, prices) {
        Ok(s) => {
            let line = output::cost_line(&s, prices);
            line.strip_prefix("fusor: ").unwrap_or(&line).to_owned()
        }
        Err(e) => format!("cannot read session {id}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::Utc;
    use fusor_protocol::{
        AgentRole, CacheTtl, Effort, LogEvent, Message, ModelRef, ProviderId, RequestMeta, Role,
        SessionMeta, StopReason, Usage,
    };

    use super::*;

    /// `/clear` and `/resume` go round the one relaunch loop: a new session, or the picker.
    #[test]
    fn clear_starts_a_new_session_and_resume_opens_the_picker() {
        assert!(matches!(next(true, false), Some(Target::New)));
        assert!(matches!(next(false, true), Some(Target::Pick)));
        assert!(next(false, false).is_none());
    }

    /// `/cost` and `/stats` read the session's log as `-p` and `fusor stats` do.
    #[test]
    fn cost_and_stats_text_name_each_provider_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let meta = SessionMeta {
            created_at: Utc::now(),
            cwd: PathBuf::from("/tmp"),
            project_root: PathBuf::from("/tmp"),
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-opus-5-5".into(),
            },
            effort: Effort::Medium,
            cache_ttl: CacheTtl::OneHour,
            unattended: false,
            fusor_version: "0.0.1".into(),
            parent: None,
            role: AgentRole::Lead,
            approve_exec_config: false,
        };
        let (id, lock) = store.create_session(&meta).unwrap();
        store
            .append(&lock, &LogEvent::SessionStarted { meta })
            .unwrap();
        let prefix = store.put_blob(&lock, b"prefix").unwrap();
        store
            .append(
                &lock,
                &LogEvent::ModelTurn {
                    model: "claude-opus-5-5".into(),
                    request: RequestMeta {
                        effort: Effort::Medium,
                        cache_ttl: CacheTtl::OneHour,
                        max_tokens: 1000,
                        prefix,
                        message_count: 1,
                    },
                    message: Message {
                        role: Role::Assistant,
                        content: vec![],
                    },
                    usage: Usage {
                        input: 100,
                        output: 10,
                        ..Usage::default()
                    },
                    cost_usd: "0.25".parse().unwrap(),
                    stop: StopReason::EndTurn,
                    duration_ms: 5,
                },
            )
            .unwrap();
        drop(lock);
        let prices = stats::prices(std::path::Path::new("/nonexistent-fusor-home")).unwrap();
        let cost = cost_text(&store, &id, &prices);
        assert!(cost.starts_with("cost $0.25"), "{cost}");
        assert!(
            cost.contains("lead anthropic:claude-opus-5-5 $0.25"),
            "{cost}"
        );
        assert_eq!(
            spent(&store, &id, &prices),
            "0.25".parse::<Decimal>().unwrap()
        );
        let stats = stats_text(&store, &id, &prices);
        assert!(stats.contains(&format!("Session {id}")), "{stats}");
        assert!(stats.contains("anthropic:claude-opus-5-5"), "{stats}");
    }
}
