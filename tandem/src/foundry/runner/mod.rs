//! Runs Foundry agents.
//!
//! [`AgentRunner`] starts one agent run and streams [`RunnerEvent`]s back. The
//! [`sidecar::SidecarRunner`] runs the agent in the `tandem-agent` sidecar, which wraps
//! the official Claude Agent SDK. The [`mock::MockAgentRunner`] replays recorded events
//! for tests. [`session::WorkerRunner`] drives a worker slot on top of a runner.

pub mod agy;
pub mod antigravity;
pub mod antigravity_status;
pub mod env;
pub mod events;
pub mod gemini_key;
pub mod installed;
pub mod ledger;
pub mod mock;
pub mod policy;
pub mod prices;
pub mod provider;
pub mod session;
pub mod settings;
pub mod sidecar;
pub mod tree_guard;

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::foundry::store::FoundryDbError;
use crate::foundry::store::models::SlotRole;

pub use events::RunnerEvent;

/// The longest a run may take unless its request says otherwise.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(60 * 60);
/// The most agent turns a run may take unless its request says otherwise.
pub const DEFAULT_MAX_TURNS: u32 = 200;

/// What a run must hand back when it finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputKind {
    /// A summary and the files changed, checked against a schema.
    Completion,
    /// A review verdict and its findings, checked against a schema.
    Review,
    /// The agent's final text, reported as a completion without files.
    Text,
}

/// One agent run.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRunRequest {
    pub run_id: String,
    pub role: SlotRole,
    pub cwd: PathBuf,
    pub prompt: String,
    pub model: String,
    pub slot: Option<u32>,
    pub task: Option<String>,
    pub sprint: Option<String>,
    /// Tools that run without asking. Only read-only tools are passed on: every other
    /// tool goes through the role policy.
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub write_roots: Vec<PathBuf>,
    /// The workspace's skill scripts, relative to `cwd`, that a planner may run. Other roles
    /// ignore it.
    pub allowed_commands: Vec<PathBuf>,
    /// Unix sockets sandboxed commands may connect to, such as the Foundry socket.
    pub unix_sockets: Vec<PathBuf>,
    pub output: OutputKind,
    pub deadline: Duration,
    /// Tokens this run may still use. `Some(0)` refuses the run.
    pub budget_tokens: Option<u64>,
    pub max_turns: u32,
    /// The branch a reviewer compares its checkout with.
    pub review_base: Option<String>,
    /// A session to resume.
    pub resume: Option<String>,
    /// The sign-in for this run; the runner's own when `None`.
    pub sign_in: Option<env::SignIn>,
    /// `TANDEM_RUN_*` variables for the agent; other names are dropped.
    pub run_env: Vec<(String, String)>,
}

impl AgentRunRequest {
    pub fn new(
        run_id: impl Into<String>,
        role: SlotRole,
        cwd: PathBuf,
        prompt: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            role,
            cwd,
            prompt: prompt.into(),
            model: model.into(),
            slot: None,
            task: None,
            sprint: None,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            write_roots: Vec::new(),
            allowed_commands: Vec::new(),
            unix_sockets: Vec::new(),
            output: OutputKind::Completion,
            deadline: DEFAULT_DEADLINE,
            budget_tokens: None,
            max_turns: DEFAULT_MAX_TURNS,
            review_base: None,
            resume: None,
            sign_in: None,
            run_env: Vec::new(),
        }
    }
}

/// How a run ended, as recorded in its `worker_run` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Success,
    Failed,
    Preempted,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "SUCCESS",
            Self::Failed => "FAILED",
            Self::Preempted => "PREEMPTED",
        }
    }
}

/// The `worker_run` status while a run is going.
pub const STARTED: &str = "STARTED";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnd {
    pub status: RunStatus,
    /// Why a failed run failed: `deadline`, `budget`, `api_key_source`,
    /// `invalid_output`, `line_too_large`, `agent_error`, `sidecar_exit` and others.
    pub failure: Option<String>,
    pub session_id: Option<String>,
}

impl RunEnd {
    pub fn success(session_id: Option<String>) -> Self {
        Self {
            status: RunStatus::Success,
            failure: None,
            session_id,
        }
    }

    pub fn failed(failure: impl Into<String>, session_id: Option<String>) -> Self {
        Self {
            status: RunStatus::Failed,
            failure: Some(failure.into()),
            session_id,
        }
    }

    pub fn preempted(session_id: Option<String>) -> Self {
        Self {
            status: RunStatus::Preempted,
            failure: None,
            session_id,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("the run has no token budget left")]
    OverBudget,
    #[error("invalid run request: {0}")]
    InvalidRequest(String),
    #[error("{0}")]
    NotInstalled(String),
    #[error("{0}")]
    Refused(String),
    #[error("could not start the agent: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("the mock runner has no script for run {0}")]
    NoScript(String),
    #[error(transparent)]
    Store(#[from] FoundryDbError),
}

/// What the host asks of a running agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCommand {
    /// Stop, letting the agent save its session.
    Stop,
    /// A note for the agent, sent as the user's next message.
    Message(String),
}

/// A running agent. Cloning it gives another handle to the same run.
#[derive(Debug, Clone)]
pub struct AgentHandle {
    run_id: String,
    commands: mpsc::UnboundedSender<HostCommand>,
    end: watch::Receiver<Option<RunEnd>>,
    pid: Option<u32>,
}

/// The runner's side of an [`AgentHandle`].
#[derive(Debug)]
pub struct RunControl {
    commands: mpsc::UnboundedReceiver<HostCommand>,
    end: watch::Sender<Option<RunEnd>>,
}

impl AgentHandle {
    pub fn channel(run_id: impl Into<String>) -> (Self, RunControl) {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (end_tx, end_rx) = watch::channel(None);
        (
            Self {
                run_id: run_id.into(),
                commands: command_tx,
                end: end_rx,
                pid: None,
            },
            RunControl {
                commands: command_rx,
                end: end_tx,
            },
        )
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The handle of a run whose process is `pid`, for the slot to record.
    pub fn with_pid(mut self, pid: Option<u32>) -> Self {
        self.pid = pid;
        self
    }

    /// The run's process, when it has one. Only shown and recorded: nothing ever
    /// signals a process by a recorded id, which may since belong to another one.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Asks the run to stop. Returns at once; [`AgentHandle::wait`] reports the end.
    pub fn request_stop(&self) {
        let _ = self.commands.send(HostCommand::Stop);
    }

    /// Sends the agent a note as the user's next message.
    pub fn send_message(&self, text: impl Into<String>) {
        let _ = self.commands.send(HostCommand::Message(text.into()));
    }

    pub fn ended(&self) -> Option<RunEnd> {
        self.end.borrow().clone()
    }

    /// Waits for the run to end.
    pub async fn wait(&self) -> RunEnd {
        let mut end = self.end.clone();
        match end.wait_for(Option::is_some).await {
            Ok(value) => value
                .clone()
                .unwrap_or_else(|| RunEnd::failed("lost", None)),
            Err(_) => RunEnd::failed("lost", None),
        }
    }
}

impl RunControl {
    /// The next thing a handle asks; never resolves once every handle is gone.
    pub async fn next_command(&mut self) -> HostCommand {
        match self.commands.recv().await {
            Some(command) => command,
            None => std::future::pending().await,
        }
    }

    pub fn finish(self, end: RunEnd) {
        let _ = self.end.send(Some(end));
    }
}

/// Starts agent runs.
pub trait AgentRunner: Send + Sync {
    /// Starts one run. Its events go to `tx`; the channel closes when the run ends.
    /// Heartbeats are dropped while `tx` is full; every other event waits for room.
    fn spawn(
        &self,
        req: AgentRunRequest,
        tx: mpsc::Sender<RunnerEvent>,
    ) -> impl Future<Output = Result<AgentHandle, RunnerError>> + Send;

    /// Stops a run, letting the agent save its session first, and waits for it to end.
    /// The run is recorded as preempted.
    fn checkpoint_and_stop(
        &self,
        handle: &AgentHandle,
    ) -> impl Future<Output = Result<(), RunnerError>> + Send;
}

/// A run id names the run's log file, so it is kept to a safe file name.
pub fn valid_run_id(id: &str) -> bool {
    (1..=96).contains(&id.len())
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
