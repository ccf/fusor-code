//! Script the plan provider in an isolated home, leaving launch and its source intact.

use std::{env, fs, path::Path, sync::Arc};

use fusor_agent::{FakeProvider, ScanningProvider, ScriptedTurn};
use fusor_protocol::{ContentBlock, ErrorClass, Message, ProviderId, Role, StopReason, Usage};
use fusor_provider::{ProviderError, pairing::SIDEKICK};
use fusor_secrets::Scanner;
use fusor_store::SessionStore;

use crate::access::{Backend, Snapshot};
use crate::launch::OpenedPlan;
use crate::{exit, login};

const SUB: &str = "fake-sub";

/// A scripted terminal must never fall through to the real issuer, even
/// when a stray key selects the browser row in a test of another branch.
pub(crate) fn scripted() -> bool {
    env::var_os("FUSOR_RIG_SIGNIN").is_some() || env::var_os("FUSOR_FAKE_PROVIDER").is_some()
}

fn start_home(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let marker = dir.join("signin-rig");
    env::var_os("FUSOR_HOME").as_deref() == Some(dir.as_os_str())
        && fs::symlink_metadata(dir)
            .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0)
        && fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file() && m.len() == SUB.len() as u64)
        && fs::read_to_string(marker).is_ok_and(|s| s == SUB)
}

pub(crate) async fn register(
    command: &login::LoginContext<'_>,
    input: &mut fusor_tui::Input,
) -> Result<(String, SessionStore), u8> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let dir = &command.paths.fusor_dir;
    let path = dir.join("chatgpt-auth.json");
    let (success, returning) = match env::var("FUSOR_RIG_SIGNIN").as_deref() {
        Ok("start") => (true, false),
        Ok("start-fail") => (false, false),
        Ok("returning") => (true, true),
        _ => return Err(exit::USAGE),
    };
    let record = serde_json::json!({
        "version":1, "issuer":"https://auth.openai.com", "state":"signed_in",
        "account":{"sub":SUB,"email":null}, "clients":{(SUB):"fake-client"},
        "pending_client":null, "plan_usage":true, "notice_shown":false,
        "tokens":{"access_token":"fake-access", "refresh_token":"fake-refresh",
            "scope":"chatgpt.tokens.use.direct", "expires_at":"2099-01-01T00:00:00Z",
            "earliest_refresh_at":"2099-01-01T00:00:00Z", "refresh_issued_at":"2026-01-01T00:00:00Z"}
    });
    // A new registration still requires an absent file. The only record
    // the returning-account test can replace is its exact ended fixture.
    let expected_file = || match fs::symlink_metadata(&path) {
        Err(e) => !returning && e.kind() == std::io::ErrorKind::NotFound,
        Ok(m) if returning && m.is_file() && m.len() <= 1024 => {
            let mut ended = record.clone();
            ended["state"] = "ended".into();
            ended["tokens"] = serde_json::Value::Null;
            fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|saved| saved == ended)
        }
        _ => false,
    };
    if !start_home(dir) || !expected_file() {
        return Err(exit::USAGE);
    }
    let store = SessionStore::open(dir).map_err(|_| exit::FAILED)?;
    let mut marker = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("page-attempts"))
        .map_err(|_| exit::FAILED)?;
    if !login::rig_page("https://example.test/signin", |_| {
        writeln!(marker, "{}", std::process::id()).is_ok() && success
    }) {
        return Err(exit::FAILED);
    }
    crate::prechat::rig_wait("FUSOR_RIG_HOLD_AFTER_PAGE", "after page");
    if !returning
        && !login::confirm_with(
            vec!["Signed in to ChatGPT as a@example.test.".into()],
            input,
        )
        .await
    {
        eprintln!("Not signed in. Nothing was stored.\nTokens revoked.");
        return Err(exit::FAILED);
    }
    if returning {
        if !expected_file() {
            return Err(exit::USAGE);
        }
        crate::credentials::write_whole(&path, record.to_string().as_bytes(), 0o600)
            .map_err(|_| exit::FAILED)?;
    } else {
        let file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|_| exit::FAILED)?;
        serde_json::to_writer(file, &record).map_err(|_| exit::FAILED)?;
    }
    login::report_start(
        &format!("{}\n{}", login::SIGNED_IN, crate::launch::PLAN_NOTICE),
        true,
    )?;
    Ok((SUB.into(), store))
}

#[derive(PartialEq)]
enum Scenario {
    Lead,
    Sidekick,
    Start,
}

struct RigBackend {
    inner: Arc<dyn Backend>,
    scenario: Scenario,
}

pub(crate) fn install(inner: Arc<dyn Backend>) -> Arc<dyn Backend> {
    let Some(name) = env::var_os("FUSOR_RIG_SIGNIN") else {
        return inner;
    };
    let home =
        env::var_os("FUSOR_HOME").is_some_and(|dir| Path::new(&dir).join("signin-rig").is_file());
    let scenario = match name.to_str() {
        Some("lead-limit") if home => Scenario::Lead,
        Some("sidekick-limit" | "cancelled-limit") if home => Scenario::Sidekick,
        Some("start" | "start-fail" | "returning") if home => Scenario::Start,
        _ => {
            eprintln!("fusor: invalid FUSOR_RIG_SIGNIN or missing test home");
            std::process::exit(crate::exit::USAGE.into());
        }
    };
    Arc::new(RigBackend { inner, scenario })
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
        if self.scenario == Scenario::Start && (sub != SUB || !start_home(dir)) {
            return Err("Invalid sign-in test home or account.".into());
        }
        let mut script = Vec::new();
        if self.scenario == Scenario::Start {
            script.push(Ok(ScriptedTurn {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: "plan reply".into(),
                        extra: Default::default(),
                    }],
                },
                usage: Usage::default(),
                stop: StopReason::EndTurn,
            }));
        } else if self.scenario == Scenario::Sidekick {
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
