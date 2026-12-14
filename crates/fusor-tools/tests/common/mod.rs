//! A temporary project with its own store, shared by the Bash and output-cap tests.

#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fusor_protocol::{
    CacheIntent, CacheTier, Effort, ModelRef, ProviderId, SessionMeta, Timestamp,
};
use fusor_store::{LiveLock, SessionId, SessionStore};
use fusor_tools::{ToolCtx, ToolOutput, ToolRegistry};
use rustix::process::{Pid, test_kill_process_group};
use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub struct Fixture {
    pub _tmp: TempDir,
    pub base: PathBuf,
    pub root: PathBuf,
    pub store: Arc<SessionStore>,
    pub id: SessionId,
    pub ctx: ToolCtx,
    pub reg: ToolRegistry,
}

pub fn meta(root: &std::path::Path) -> SessionMeta {
    SessionMeta {
        created_at: Timestamp::now(),
        cwd: root.to_path_buf(),
        project_root: root.to_path_buf(),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        },
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: fusor_protocol::AgentRole::Lead,
        approve_exec_config: false,
    }
}

pub fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("project");
    fs::create_dir(&root).unwrap();
    let store = Arc::new(SessionStore::open(&base.join("fusor")).unwrap());
    let (id, lock) = store.create_session(&meta(&root)).unwrap();
    let ctx = ToolCtx::new(
        root.clone(),
        base.join("home"),
        base.join("fusor"),
        store.clone(),
        Arc::new(lock),
        CancellationToken::new(),
    );
    Fixture {
        _tmp: tmp,
        base,
        root,
        store,
        id,
        ctx,
        reg: ToolRegistry::m0_default(),
    }
}

impl Fixture {
    pub async fn call(&self, tool: &str, input: Value) -> ToolOutput {
        self.reg
            .get(tool)
            .unwrap_or_else(|| panic!("no tool {tool}"))
            .call(input, &self.ctx)
            .await
    }

    /// This session's spill directory.
    pub fn spill_dir(&self) -> PathBuf {
        self.base
            .join("fusor/sessions")
            .join(self.id.to_string())
            .join("spill")
    }

    /// A second session in the same store.
    pub fn other_session(&self) -> LiveLock {
        self.store.create_session(&meta(&self.root)).unwrap().1
    }
}

/// Whether the process group `pgid` has gone, polling for up to `within`: orphaned members
/// are reaped by init asynchronously.
pub fn group_gone(pgid: i32, within: Duration) -> bool {
    let pid = Pid::from_raw(pgid).unwrap();
    let end = Instant::now() + within;
    loop {
        match test_kill_process_group(pid) {
            Err(e) if e == rustix::io::Errno::SRCH => return true,
            _ if Instant::now() >= end => return false,
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The first line of `content` as a process id.
pub fn first_pid(content: &str) -> i32 {
    content
        .lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or_else(|| panic!("no pid on the first line of {content:?}"))
}
