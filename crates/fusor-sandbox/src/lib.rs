//! The OS sandbox's pure layer: what a sandboxed command may read and write (its scope), the
//! environment it runs with, and how a person's approval widens a scope.
//!
//! Every rule here is a function over injected paths and settings, tested on every platform
//! (Global Constraints, "Platform code is pure logic plus a thin layer"). The layers that run
//! `sandbox-exec` or `bwrap` implement [`Sandbox`] in later tasks and do no deciding: they
//! turn a [`ScopePolicy`] into a Seatbelt profile or a bubblewrap argument list.
//!
//! - **Scopes (Ruling S15).** [`ScopePolicy::sidekick`], [`ScopePolicy::gate`] and
//!   [`ScopePolicy::lead`] build a scope from the task or gate directory, or the lead's project
//!   root and git directories, the shared read set ([`SharedReads`], Ruling S16) and the fixed
//!   denies ([`FixedDenies`]). Every path a builder emits is canonical, so it is the path
//!   Seatbelt checks after resolving links.
//! - **The environment (Ruling S19).** [`env::sandbox_env`] is an allowlist applied on top of
//!   the environment `fusor-tools` already built.
//! - **Widening (Ruling S21).** [`widen::widen_for`] names the paths a command's text reaches
//!   outside its scope, as `fusor_policy::path_operands` reads them (Ruling S42), and
//!   [`ScopePolicy::widen`] adds them, keeping every mask and read-only entry.

pub mod env;
mod scope;
pub mod widen;

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::os::fd::RawFd;
use std::path::PathBuf;

pub use scope::{
    CREDENTIAL_NAMES, CredentialKind, FixedDenies, LeadScopeInputs, ReadOnly,
    SANDBOX_TOOLCHAIN_READS, ScopeKind, ScopePolicy, SharedReads, UserGitDirs, canonical,
};

/// Where a scope's proxy listens (Ruling S18): a loopback TCP port with a per-scope token on
/// macOS, a Unix socket bind-mounted into the sandbox on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyEndpoint {
    Tcp { addr: SocketAddr, token: String },
    Unix(PathBuf),
}

/// A command to run: the argument vector, its whole environment, its working directory and
/// the descriptors it keeps (Ruling S25). [`Sandbox::wrap`] returns the wrapped command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub keep_fds: Vec<RawFd>,
}

/// A wrap that failed for one command; nothing was run (Ruling S23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxError {
    /// The scope cannot be expressed safely (a mask that disappeared, a cap passed).
    Refused(String),
    /// Writing the profile or argument file failed.
    Io(String),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "the sandbox refused the command: {why}"),
            Self::Io(why) => write!(f, "the sandbox could not start: {why}"),
        }
    }
}

impl std::error::Error for SandboxError {}

/// How `/proc` is provided inside bubblewrap (Ruling S23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcMode {
    Fresh,
    Bound,
}

/// What a passing probe found (Ruling S22's `SandboxRecord`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// `macos` or `linux`.
    pub platform: &'static str,
    pub bwrap_version: Option<String>,
    pub proc_mode: Option<ProcMode>,
}

/// The sandbox cannot start: the error, the platform matrix's fix, and the matrix row it
/// comes from (Ruling S23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    pub error: String,
    pub fix: String,
    pub row: &'static str,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the sandbox is unavailable: {}; {}",
            self.error, self.fix
        )
    }
}

impl std::error::Error for Unavailable {}

/// A platform sandbox. `wrap` turns a command into one that runs inside `scope`; `probe`
/// checks once, at start, that wrapping works here. Implemented by later tasks.
pub trait Sandbox: Send + Sync {
    fn wrap(&self, cmd: CommandSpec, scope: &ScopePolicy) -> Result<CommandSpec, SandboxError>;
    fn probe(&self) -> Result<ProbeReport, Unavailable>;
}

/// The hosts a scope's proxy refused since the last call, for Bash's trusted note
/// (Ruling S18, "Saying so").
pub trait DeniedHosts: Send + Sync {
    fn take_denied_hosts(&self) -> Vec<String>;
}
