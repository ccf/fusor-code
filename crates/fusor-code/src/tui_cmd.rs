//! `fusor` with no prompt: the interactive chat with the lead, in this terminal, delegating
//! to sidekicks unless `--no-delegate` says not to.

use std::io::IsTerminal;
use std::time::Duration;

use fusor_provider::pricing::PriceTable;
use fusor_store::{SessionId, SessionStore};
use fusor_tui::{TuiLaunch, TuiText};

use crate::headless::{self, RunArgs};
use crate::launch::{self, LaunchMode};
use crate::stats::Summary;
use crate::{exit, output, stats};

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
    let code = rt.block_on(async {
        // `/clear` ends a session and starts the next one here, with a fresh launch
        // (Ruling T12).
        loop {
            let launch = match launch::prepare(&args, LaunchMode::Interactive).await {
                Ok(l) => l,
                Err(code) => return code,
            };
            let (sup, store) = (launch.sup.clone(), launch.store.clone());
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
                },
                cache_tier: launch.cache_tier,
            })
            .await;
            // What the end of the run left, once the terminal is back, as `-p` reports it.
            if let (Some(r), Some(sup)) = (&end.report, &sup) {
                for line in headless::end_notes(r, sup, &store) {
                    eprintln!("fusor: {line}");
                }
            }
            if !end.clear {
                return end.code;
            }
            eprintln!("fusor: cleared; starting a new session");
        }
    });
    rt.shutdown_timeout(Duration::from_secs(5));
    code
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
        let stats = stats_text(&store, &id, &prices);
        assert!(stats.contains(&format!("Session {id}")), "{stats}");
        assert!(stats.contains("anthropic:claude-opus-5-5"), "{stats}");
    }
}
