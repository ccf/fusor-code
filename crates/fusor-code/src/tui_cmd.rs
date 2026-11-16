//! `fusor` with no prompt: the interactive chat with the lead, in this terminal, delegating
//! to sidekicks unless `--no-delegate` says not to.

use std::io::IsTerminal;
use std::time::Duration;

use fusor_tui::{TuiLaunch, TuiText};

use crate::headless::{self, RunArgs};
use crate::launch::{self, LaunchMode};
use crate::{exit, output};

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
            text: TuiText {
                describe: output::describe,
                exit_code: |o| output::exit_code(o, None),
            },
        })
        .await;
        // What the end of the run left, once the terminal is back, as `-p` reports it.
        if let (Some(r), Some(sup)) = (&end.report, &sup) {
            for line in headless::end_notes(r, sup, &store) {
                eprintln!("fusor: {line}");
            }
        }
        end.code
    });
    rt.shutdown_timeout(Duration::from_secs(5));
    code
}
