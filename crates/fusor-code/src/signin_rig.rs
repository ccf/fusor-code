//! Script the plan provider in an isolated home, leaving launch and its source intact.

use std::{env, path::Path, sync::Arc};

use fusor_agent::{FakeProvider, ScanningProvider, ScriptedTurn};
use fusor_protocol::{ContentBlock, ErrorClass, Message, ProviderId, Role, StopReason, Usage};
use fusor_provider::{ProviderError, pairing::SIDEKICK};
use fusor_secrets::Scanner;

use crate::access::{Backend, Snapshot};
use crate::launch::OpenedPlan;

struct RigBackend {
    inner: Arc<dyn Backend>,
    lead: bool,
}

pub(crate) fn install(inner: Arc<dyn Backend>) -> Arc<dyn Backend> {
    let Some(name) = env::var_os("FUSOR_RIG_SIGNIN") else {
        return inner;
    };
    let home =
        env::var_os("FUSOR_HOME").is_some_and(|dir| Path::new(&dir).join("signin-rig").is_file());
    let lead = match name.to_str() {
        Some("lead-limit") if home => true,
        Some("sidekick-limit" | "cancelled-limit") if home => false,
        _ => {
            eprintln!("fusor: invalid FUSOR_RIG_SIGNIN or missing test home");
            std::process::exit(crate::exit::USAGE.into());
        }
    };
    Arc::new(RigBackend { inner, lead })
}

impl Backend for RigBackend {
    fn snapshot(&self, dir: &Path, scanner: &Scanner) -> Result<Snapshot, String> {
        self.inner.snapshot(dir, scanner)
    }

    fn open_plan(
        &self,
        dir: &Path,
        scanner: &Arc<Scanner>,
        sub: &str,
        base_url_set: bool,
    ) -> Result<OpenedPlan, String> {
        let mut opened = self.inner.open_plan(dir, scanner, sub, base_url_set)?;
        let mut script = Vec::new();
        if !self.lead {
            script.push(Ok(ScriptedTurn {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::ToolUse {
                        id: "read".into(),
                        name: "Read".into(),
                        input: serde_json::json!({"file_path":"a.txt"}),
                        extra: Default::default(),
                    }],
                },
                usage: Usage {
                    input: 10,
                    output: 5,
                    ..Default::default()
                },
                stop: StopReason::ToolUse,
            }));
        }
        script.push(Err(ProviderError {
            class: ErrorClass::PlanLimit,
            status: Some(429),
            message: "plan limit".into(),
            usage: None,
        }));
        let fake = FakeProvider::new(script)
            .with_id(ProviderId::OpenAi)
            .on_plan()
            .with_models(vec![SIDEKICK.into()]);
        opened.provider = Arc::new(ScanningProvider {
            inner: Arc::new(fake),
            scanner: scanner.clone(),
        });
        Ok(opened)
    }
}
