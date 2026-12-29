//! Runs agents in the `tandem-agent` sidecar (`tandem/sidecar`), a Bun program that
//! wraps the official Claude Agent SDK.
//!
//! The host writes one run request to the sidecar's stdin and reads SDK messages and
//! `tandem_*` lines from its stdout, one JSON object per line. Control lines go back
//! on stdin: permission replies, `interrupt` and `close`. Every line is logged,
//! redacted, to `.factory/logs/<run>.ndjson`.
//!
//! A run is stopped in steps: `interrupt`, then `close`, then SIGTERM to the
//! sidecar's process group, then SIGKILL, waiting between each.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::models::{Actor, ActorKind, QuestionSeverity, SlotRole};
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, guard_symlink, private_dir, private_file};

use super::agy::{self, AgyLaunch, Said};
use super::antigravity::{KEY_SOURCE, SdkLaunch};
use super::env::{RUN_PREFIX, SignIn, antigravity_env, sidecar_env};
use super::events::{CompletionOutput, ReviewOutput, completion_schema, review_schema};
use super::ledger::{ModelTokens, price_rows, usage_event, write_ledger, write_run};
use super::policy::{Decision, READ_ONLY_TOOLS, RolePolicy};
use super::prices::today_iso_date;
use super::tree_guard::{RunGuard, Snapshot, changed_outside};
use super::{
    AgentHandle, AgentRunRequest, AgentRunner, HostCommand, OutputKind, RunControl, RunEnd,
    RunnerError, RunnerEvent, valid_run_id,
};

pub const PROTOCOL_VERSION: u64 = 1;
/// Rules the SDK denies for every run, before the role policy is asked.
pub const BASELINE_DENIED: &[&str] = &[
    "Bash(git push *)",
    "Bash(git remote *)",
    "Bash(gh *)",
    "Bash(glab *)",
    "WebFetch",
    "WebSearch",
];
pub const DEFAULT_LINE_CAP: usize = 1024 * 1024;
pub const DEFAULT_LOG_CAP: u64 = 64 * 1024 * 1024;
pub(super) const MAX_TURNS_CAP: u32 = 500;
const MAX_ACTIVITY_CHARS: usize = 120;
const MAX_DECISION_PROMPT: usize = 4_000;
const MAX_DECISION_OPTION: usize = 500;
const MAX_USER_MESSAGE: usize = 8_000;
/// How long to keep reading the sidecar's output after it exits.
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);
const RUN_SETUP: &str = "./run.sh";

/// How the sidecar is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Where the sidecar and the programs it needs may be.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    /// The sidecar installed by the setup script.
    pub installed: Option<PathBuf>,
    /// `TANDEM_AGENT_SIDECAR`: a sidecar program to run as it is.
    pub env_override: Option<PathBuf>,
    /// `tandem/sidecar/src/main.ts` in a source checkout.
    pub checkout: Option<PathBuf>,
    pub bun: Option<PathBuf>,
    pub claude: Option<PathBuf>,
}

impl Sources {
    pub fn discover() -> Self {
        let path = std::env::var("PATH").unwrap_or_default();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let bun_dirs: Vec<PathBuf> = home.iter().map(|h| h.join(".bun/bin")).collect();
        let existing = |p: PathBuf| p.is_file().then_some(p);
        Self {
            installed: released_agent().or_else(|| {
                home.as_ref()
                    .map(|h| h.join(".agent-workspace/tandem-agent/src/main.ts"))
                    .and_then(existing)
            }),
            env_override: std::env::var_os("TANDEM_AGENT_SIDECAR")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .and_then(existing),
            checkout: existing(Path::new(env!("CARGO_MANIFEST_DIR")).join("sidecar/src/main.ts")),
            bun: crate::web_deps::find_executable("bun", &path, &bun_dirs),
            claude: crate::web_deps::find_executable("claude", &path, &[]),
        }
    }
}

/// The agent this executable holds, once `tandem agent-setup` has installed it.
/// A file changed since then is put back before it is used.
fn released_agent() -> Option<PathBuf> {
    let payload = crate::agent_setup::embedded()?;
    let dir = crate::agent_setup::agent_dir(
        &crate::registry::resolve_state_dir(),
        env!("CARGO_PKG_VERSION"),
    );
    let usable = crate::agent_setup::installed(&dir, &payload)
        && crate::agent_setup::write_files(&dir, &payload).is_ok();
    usable.then(|| dir.join(crate::agent_setup::SCRIPT))
}

/// Picks how to start the sidecar: the installed one, then `TANDEM_AGENT_SIDECAR`,
/// then a source checkout. Returns the command and the `claude` program it drives.
pub fn locate(sources: &Sources) -> Result<(SidecarCommand, PathBuf), RunnerError> {
    let claude = sources.claude.clone().ok_or_else(|| {
        RunnerError::NotInstalled(format!(
            "Claude Code (claude) is not on PATH: run {RUN_SETUP} to install it"
        ))
    })?;
    let with_bun = |script: &Path| -> Result<SidecarCommand, RunnerError> {
        let bun = sources.bun.clone().ok_or_else(|| {
            RunnerError::NotInstalled(format!(
                "bun is needed to run the Foundry agent: run {RUN_SETUP} to install it"
            ))
        })?;
        Ok(SidecarCommand {
            program: bun,
            args: vec![script.display().to_string()],
        })
    };
    let command = if let Some(script) = &sources.installed {
        with_bun(script)?
    } else if let Some(program) = &sources.env_override {
        SidecarCommand {
            program: program.clone(),
            args: Vec::new(),
        }
    } else if let Some(script) = &sources.checkout {
        with_bun(script)?
    } else {
        return Err(RunnerError::NotInstalled(format!(
            "the Foundry agent (tandem-agent) is not installed: run {}",
            if crate::agent_setup::embedded().is_some() {
                "tandem agent-setup"
            } else {
                RUN_SETUP
            }
        )));
    };
    Ok((command, claude))
}

/// How long each stop step waits for the sidecar to exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopTimings {
    pub after_interrupt: Duration,
    pub after_close: Duration,
    pub after_term: Duration,
}

impl Default for StopTimings {
    fn default() -> Self {
        Self {
            after_interrupt: Duration::from_secs(5),
            after_close: Duration::from_secs(3),
            after_term: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SidecarConfig {
    pub command: SidecarCommand,
    pub claude: PathBuf,
    /// The `.factory` directory: logs go to `logs/`, the empty forge config to
    /// `runner/forge-config`.
    pub factory_dir: PathBuf,
    pub sign_in: SignIn,
    /// The environment the agent's allowlist is picked from.
    pub host_env: Vec<(String, String)>,
    pub timings: StopTimings,
    pub line_cap: usize,
    pub log_cap: u64,
}

impl SidecarConfig {
    pub fn discover(factory_dir: PathBuf, sign_in: SignIn) -> Result<Self, RunnerError> {
        let (command, claude) = locate(&Sources::discover())?;
        Ok(Self {
            command,
            claude,
            factory_dir,
            sign_in,
            host_env: std::env::vars().collect(),
            timings: StopTimings::default(),
            line_cap: DEFAULT_LINE_CAP,
            log_cap: DEFAULT_LOG_CAP,
        })
    }
}

/// Which agent a runner's sidecar drives.
#[derive(Debug)]
pub(super) enum Launch {
    Claude,
    Antigravity(SdkLaunch),
    Agy(AgyLaunch),
}

pub struct SidecarRunner<D: FoundryDb> {
    repo: Repo<D>,
    launch: Arc<Launch>,
    config: Arc<SidecarConfig>,
    redaction: Arc<RedactContext>,
}

impl<D: FoundryDb> SidecarRunner<D> {
    pub fn new(repo: Repo<D>, config: SidecarConfig) -> Self {
        Self::launching(repo, config, Launch::Claude)
    }

    pub(super) fn launching(repo: Repo<D>, config: SidecarConfig, launch: Launch) -> Self {
        let mut pairs: Vec<(&str, &str)> = config
            .host_env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        if let Launch::Antigravity(sdk) = &launch {
            pairs.push((KEY_SOURCE, sdk.key_for_redaction()));
        }
        let redaction = RedactContext::from_pairs(pairs);
        Self {
            repo,
            launch: Arc::new(launch),
            config: Arc::new(config),
            redaction: Arc::new(redaction),
        }
    }

    fn request_line(&self, req: &AgentRunRequest) -> Value {
        let allowed: Vec<&String> = req
            .allowed_tools
            .iter()
            .filter(|t| READ_ONLY_TOOLS.contains(&t.as_str()))
            .collect();
        let mut denied: Vec<String> = req.disallowed_tools.clone();
        for rule in BASELINE_DENIED {
            if !denied.iter().any(|d| d == rule) {
                denied.push((*rule).to_string());
            }
        }
        let paths = |list: &[PathBuf]| {
            list.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
        };
        let mut line = json!({
            "protocol": PROTOCOL_VERSION,
            "run_id": req.run_id,
            "role": role_name(req.role),
            "prompt": req.prompt,
            "cwd": req.cwd.display().to_string(),
            "model": req.model,
            "max_turns": req.max_turns.clamp(1, MAX_TURNS_CAP),
            "allowed_tools": allowed,
            "disallowed_tools": denied,
            "write_roots": paths(&req.write_roots),
            "unix_sockets": paths(&req.unix_sockets),
            "claude_path": self.config.claude.display().to_string(),
            "permission_mode": "default",
        });
        if let Some(schema) = output_schema(req.output) {
            line["output_schema"] = schema;
        }
        if let Some(session) = &req.resume {
            line["resume"] = json!(session);
        }
        line
    }

    /// An empty private directory `gh` and `glab` read instead of the user's config.
    fn forge_config_dir(&self) -> Result<PathBuf, RunnerError> {
        let runner_dir = self.config.factory_dir.join("runner");
        private_dir(&self.config.factory_dir)?;
        private_dir(&runner_dir)?;
        let dir = runner_dir.join("forge-config");
        guard_symlink(&dir)?;
        let has_entries = std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some());
        if has_entries {
            std::fs::remove_dir_all(&dir)?;
        }
        private_dir(&dir)?;
        Ok(dir)
    }

    fn open_log(&self, run_id: &str) -> Result<(File, String), RunnerError> {
        let logs = self.config.factory_dir.join("logs");
        private_dir(&logs)?;
        let path = logs.join(format!("{run_id}.ndjson"));
        guard_symlink(&path)?;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
        }
        let file = options.open(&path)?;
        private_file(&path)?;
        Ok((file, path.display().to_string()))
    }
}

pub(super) fn output_schema(output: OutputKind) -> Option<Value> {
    match output {
        OutputKind::Completion => Some(completion_schema()),
        OutputKind::Review => Some(review_schema()),
        OutputKind::Text => None,
    }
}

pub(super) fn role_name(role: SlotRole) -> &'static str {
    match role {
        SlotRole::Planner => "planner",
        SlotRole::Coder => "coder",
        SlotRole::Reviewer => "reviewer",
        SlotRole::Integrator => "integrator",
        SlotRole::Hotfixer => "hotfixer",
    }
}

impl<D: FoundryDb> AgentRunner for SidecarRunner<D> {
    async fn spawn(
        &self,
        req: AgentRunRequest,
        tx: mpsc::Sender<RunnerEvent>,
    ) -> Result<AgentHandle, RunnerError> {
        if !valid_run_id(&req.run_id) {
            return Err(RunnerError::InvalidRequest(format!(
                "bad run id {:?}",
                req.run_id
            )));
        }
        if req.budget_tokens == Some(0) {
            return Err(RunnerError::OverBudget);
        }
        if !req.cwd.is_absolute() || req.write_roots.iter().any(|r| !r.is_absolute()) {
            return Err(RunnerError::InvalidRequest("paths must be absolute".into()));
        }
        let mut args = self.config.command.args.clone();
        let mut watched = None;
        match &*self.launch {
            Launch::Claude => {
                if req.cwd.join(".git").exists()
                    && let Ok(before) = look(&RunGuard {
                        factory_dir: self.config.factory_dir.clone(),
                        cwd: req.cwd.clone(),
                        trees: Vec::new(),
                    })
                    .await
                {
                    watched = Some(Watched {
                        guard: RunGuard {
                            factory_dir: self.config.factory_dir.clone(),
                            cwd: req.cwd.clone(),
                            trees: Vec::new(),
                        },
                        before,
                    });
                }
            }
            Launch::Antigravity(sdk) => {
                sdk.prepare(&req)?;
                if req.cwd.join(".git").exists()
                    && let Ok(before) = look(&RunGuard {
                        factory_dir: self.config.factory_dir.clone(),
                        cwd: req.cwd.clone(),
                        trees: Vec::new(),
                    })
                    .await
                {
                    watched = Some(Watched {
                        guard: RunGuard {
                            factory_dir: self.config.factory_dir.clone(),
                            cwd: req.cwd.clone(),
                            trees: Vec::new(),
                        },
                        before,
                    });
                }
            }
            Launch::Agy(launch) => {
                AgyLaunch::check(&req)?;
                args.extend(launch.args(&req));
                watched = Some(Watched {
                    guard: launch.guard.clone(),
                    before: look(&launch.guard).await.map_err(RunnerError::Refused)?,
                });
            }
        }
        let forge = self.forge_config_dir()?;
        let (log_file, log_path) = self.open_log(&req.run_id)?;
        let mut run_env: Vec<(String, String)> = req
            .run_env
            .iter()
            .filter(|(name, _)| name.starts_with(RUN_PREFIX))
            .cloned()
            .collect();
        run_env.push(("TANDEM_RUN_ID".into(), req.run_id.clone()));
        let host_env = &self.config.host_env;
        let (env, request) = match &*self.launch {
            Launch::Claude => {
                let sign_in = req.sign_in.unwrap_or(self.config.sign_in);
                (
                    sidecar_env(host_env, sign_in, &forge, &run_env),
                    self.request_line(&req),
                )
            }
            Launch::Antigravity(sdk) => (
                antigravity_env(host_env, &forge, &run_env),
                sdk.request_line(&req),
            ),
            Launch::Agy(_) => (
                antigravity_env(host_env, &forge, &run_env),
                AgyLaunch::input_line(&req),
            ),
        };

        write_run(&self.repo, &req, None, &[], Some(log_path.clone())).await?;

        let mut command = Command::new(&self.config.command.program);
        command
            .args(&args)
            .env_clear()
            .envs(env)
            .current_dir(&req.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = match spawn_retrying(&mut command).await {
            Ok(child) => child,
            Err(error) => {
                let end = RunEnd::failed("spawn", None);
                let _ = write_run(&self.repo, &req, Some(&end), &[], Some(log_path)).await;
                return Err(RunnerError::Spawn(error));
            }
        };
        let mut stdin = child.stdin.take();
        if let Some(pipe) = stdin.as_mut() {
            let mut bytes = serde_json::to_vec(&request).unwrap_or_default();
            bytes.push(b'\n');
            // `agy` takes one turn per line and ends once its input is closed.
            if pipe.write_all(&bytes).await.is_err() || matches!(&*self.launch, Launch::Agy(_)) {
                stdin = None;
            }
        }
        let (out_tx, out_rx) = mpsc::channel(64);
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(read_stdout(stdout, self.config.line_cap, out_tx));
        }
        let log = Arc::new(std::sync::Mutex::new(RunLog::new(
            log_file,
            self.config.log_cap,
            self.redaction.clone(),
        )));
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(read_stderr(stderr, self.config.line_cap, log.clone()));
        }

        let (handle, control) = AgentHandle::channel(req.run_id.clone());
        let handle = handle.with_pid(child.id());
        let policy = RolePolicy::for_request(&req);
        let driver = Driver {
            repo: self.repo.clone(),
            launch: self.launch.clone(),
            config: self.config.clone(),
            redaction: self.redaction.clone(),
            deadline: Instant::now() + req.deadline,
            req,
            policy,
            watched,
            pid: child.id(),
            tx: Some(tx),
            stdin,
            log,
            log_path,
            session_id: None,
            failure: None,
            sidecar_error: None,
            preempt: false,
            completed: false,
            decided: false,
            stopping: None,
            rows: Vec::new(),
            running: ModelTokens::default(),
            seen_messages: HashSet::new(),
        };
        tokio::spawn(driver.run(child, out_rx, control));
        Ok(handle)
    }

    async fn checkpoint_and_stop(&self, handle: &AgentHandle) -> Result<(), RunnerError> {
        handle.request_stop();
        handle.wait().await;
        Ok(())
    }
}

/// Starts a program, retrying while it is busy: on Linux, `exec` fails
/// with `ETXTBSY` while another thread that forked holds the file open for writing.
pub(super) async fn spawn_retrying(command: &mut Command) -> std::io::Result<Child> {
    let mut tries: u64 = 0;
    loop {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 5 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20 * tries)).await;
            }
            result => return result,
        }
    }
}

enum Out {
    Line(String),
    TooLarge,
}

async fn read_stdout(stdout: tokio::process::ChildStdout, cap: usize, tx: mpsc::Sender<Out>) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let limit = u64::try_from(cap).unwrap_or(u64::MAX).saturating_add(1);
        match (&mut reader).take(limit).read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                } else if buf.len() > cap {
                    let _ = tx.send(Out::TooLarge).await;
                    let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
                    return;
                }
                let line = String::from_utf8_lossy(&buf).into_owned();
                if tx.send(Out::Line(line)).await.is_err() {
                    return;
                }
            }
        }
    }
}

async fn read_stderr(
    stderr: tokio::process::ChildStderr,
    cap: usize,
    log: Arc<std::sync::Mutex<RunLog>>,
) {
    let mut reader = BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let limit = u64::try_from(cap).unwrap_or(u64::MAX).saturating_add(1);
        match (&mut reader).take(limit).read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf);
                lock(&log).text("stderr", text.trim_end());
            }
        }
    }
}

fn lock(log: &std::sync::Mutex<RunLog>) -> std::sync::MutexGuard<'_, RunLog> {
    log.lock().unwrap_or_else(|e| e.into_inner())
}

/// The run's NDJSON log: every entry redacted, the whole file capped.
struct RunLog {
    file: File,
    written: u64,
    cap: u64,
    full: bool,
    redaction: Arc<RedactContext>,
}

impl RunLog {
    fn new(file: File, cap: u64, redaction: Arc<RedactContext>) -> Self {
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Self {
            file,
            written,
            cap,
            full: false,
            redaction,
        }
    }

    fn entry(&mut self, key: &str, kind: &str, text: &str) {
        if self.full {
            return;
        }
        let safe = redact(text, &self.redaction).into_string();
        let mut line = json!({ "at": now(), key: kind, "text": safe }).to_string();
        line.push('\n');
        let size = u64::try_from(line.len()).unwrap_or(u64::MAX);
        if self.written.saturating_add(size) > self.cap {
            self.full = true;
            line = json!({ "at": now(), "stream": "host", "text": "log cap reached" }).to_string()
                + "\n";
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written = self.written.saturating_add(size);
        }
    }

    fn text(&mut self, stream: &str, text: &str) {
        self.entry("stream", stream, text);
    }

    fn event(&mut self, event: &RunnerEvent) {
        let text = serde_json::to_string(event).unwrap_or_default();
        self.entry("runner_event", event_name(event), &text);
    }
}

fn event_name(event: &RunnerEvent) -> &'static str {
    match event {
        RunnerEvent::Heartbeat { .. } => "heartbeat",
        RunnerEvent::Usage { .. } => "usage",
        RunnerEvent::DecisionRequired { .. } => "decision_required",
        RunnerEvent::ReviewResult { .. } => "review_result",
        RunnerEvent::Completed { .. } => "completed",
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Interrupted,
    Closed,
    Terminated,
    Killed,
}

enum Wake {
    Line(String),
    TooLarge,
    StdoutDone,
    Exited(Option<ExitStatus>),
    Stop,
    Message(String),
    Deadline,
    NextStage,
    Drained,
}

async fn look(guard: &RunGuard) -> Result<Snapshot, String> {
    let guard = guard.clone();
    tokio::task::spawn_blocking(move || guard.take())
        .await
        .map_err(|e| e.to_string())?
}

/// What an `agy` run must not change, and how it was before the run.
struct Watched {
    guard: RunGuard,
    before: Snapshot,
}

struct Driver<D: FoundryDb> {
    repo: Repo<D>,
    launch: Arc<Launch>,
    config: Arc<SidecarConfig>,
    redaction: Arc<RedactContext>,
    req: AgentRunRequest,
    policy: RolePolicy,
    watched: Option<Watched>,
    pid: Option<u32>,
    tx: Option<mpsc::Sender<RunnerEvent>>,
    stdin: Option<ChildStdin>,
    log: Arc<std::sync::Mutex<RunLog>>,
    log_path: String,
    deadline: Instant,
    session_id: Option<String>,
    failure: Option<String>,
    sidecar_error: Option<String>,
    preempt: bool,
    completed: bool,
    decided: bool,
    stopping: Option<(Stage, Instant)>,
    /// Per-model usage from the result message.
    rows: Vec<ModelTokens>,
    /// Usage counted from assistant messages while the run goes, for the budget.
    running: ModelTokens,
    seen_messages: HashSet<String>,
}

impl<D: FoundryDb> Driver<D> {
    async fn run(
        mut self,
        mut child: Child,
        mut out: mpsc::Receiver<Out>,
        mut control: RunControl,
    ) {
        let pid = child.id();
        let mut stdout_done = false;
        let mut exited = false;
        let mut deadline_hit = false;
        let mut drain_until: Option<Instant> = None;
        loop {
            if exited && stdout_done {
                break;
            }
            let stage_at = self.stopping.map(|(_, at)| at);
            let wake = tokio::select! {
                line = out.recv(), if !stdout_done => match line {
                    Some(Out::Line(line)) => Wake::Line(line),
                    Some(Out::TooLarge) => Wake::TooLarge,
                    None => Wake::StdoutDone,
                },
                status = child.wait(), if !exited => Wake::Exited(status.ok()),
                command = control.next_command() => match command {
                    HostCommand::Stop => Wake::Stop,
                    HostCommand::Message(text) => Wake::Message(text),
                },
                () = sleep_until(self.deadline), if !deadline_hit => Wake::Deadline,
                () = sleep_until(stage_at.unwrap_or_else(Instant::now)), if stage_at.is_some() && !exited => Wake::NextStage,
                () = sleep_until(drain_until.unwrap_or_else(Instant::now)), if drain_until.is_some() => Wake::Drained,
            };
            match wake {
                Wake::Line(line) => self.on_line(&line).await,
                Wake::TooLarge => {
                    self.fail("line_too_large", "an output line went over the cap")
                        .await
                }
                Wake::StdoutDone => stdout_done = true,
                Wake::Exited(status) => {
                    exited = true;
                    kill_group(pid, Signal::Kill);
                    drain_until = Some(Instant::now() + DRAIN_AFTER_EXIT);
                    self.log_host(&format!(
                        "sidecar exited: {}",
                        status.map_or("unknown".to_string(), |s| s.to_string())
                    ));
                }
                Wake::Stop => {
                    if self.failure.is_none() {
                        self.preempt = true;
                    }
                    self.log_host("checkpoint and stop requested");
                    self.begin_stop().await;
                }
                Wake::Message(text) => self.send_user_message(&text).await,
                Wake::Deadline => {
                    deadline_hit = true;
                    self.fail("deadline", "the run went past its deadline")
                        .await;
                }
                Wake::NextStage => self.next_stage(&mut child, pid).await,
                Wake::Drained => break,
            }
        }
        kill_group(pid, Signal::Kill);
        self.finish(control).await;
    }

    /// Fails an `agy` run that changed something it must leave alone.
    async fn check_watched(&mut self) {
        let Some(mut watched) = self.watched.take() else {
            return;
        };
        if matches!(&*self.launch, Launch::Agy(_))
            && !watched.guard.trees.is_empty()
            && let Ok(current) =
                super::installed::watched_trees(&self.repo, &self.config.factory_dir, &self.req)
                    .await
        {
            let current_set: HashSet<PathBuf> = current.into_iter().collect();
            let reviewer_cwd = (self.req.role == SlotRole::Reviewer).then_some(&self.req.cwd);
            let old_trees = watched.guard.trees;
            let mut kept_trees = Vec::new();
            let mut dropped_trees = Vec::new();
            for tree in old_trees {
                if current_set.contains(&tree) || reviewer_cwd == Some(&tree) {
                    kept_trees.push(tree);
                } else {
                    dropped_trees.push(tree);
                }
            }
            if !dropped_trees.is_empty() {
                let kept_names: HashSet<String> = kept_trees
                    .iter()
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect();
                let dropped_prefixes: Vec<String> = dropped_trees
                    .iter()
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .filter(|name| !kept_names.contains(name))
                    .map(|name| format!("{name}/"))
                    .collect();
                watched
                    .before
                    .retain(|key, _| !dropped_prefixes.iter().any(|p| key.starts_with(p)));
            }
            watched.guard.trees = kept_trees;
        }
        let changed = match look(&watched.guard).await {
            Ok(after) => changed_outside(&watched.before, &after, &[]),
            Err(why) => vec![format!("could not look: {why}")],
        };
        if changed.is_empty() {
            return;
        }
        self.log_host(&format!("changed during the run: {}", changed.join(", ")));
        self.preempt = false;
        self.failure = Some("outside_worktree".to_string());
        let actor = Actor {
            kind: ActorKind::System,
            id: "foundry".to_string(),
        };
        let details = json!({ "paths": changed });
        let (id, action) = (self.req.run_id.clone(), "run.outside_worktree");
        if let Err(error) = self.repo.audit(actor, action, &id, details).await {
            self.log_host(&format!("could not record the change: {error}"));
        }
    }

    fn route_name(&self) -> &'static str {
        match &*self.launch {
            Launch::Claude => "claude",
            Launch::Antigravity(_) => "sdk",
            Launch::Agy(_) => "agy",
        }
    }

    fn apply_pricing(&mut self) {
        let overrides = crate::foundry::config::FactoryConfig::load(
            &self.config.factory_dir,
            &crate::foundry::config::Seed::default(),
        )
        .map(|c| c.gemini_prices)
        .unwrap_or_default();
        let route = self.route_name();
        price_rows(&mut self.rows, route, &today_iso_date(), &overrides);
    }

    async fn finish(mut self, control: RunControl) {
        self.check_watched().await;
        if self.rows.is_empty() && self.running.total() > 0 {
            self.running.model = self.req.model.clone();
            self.rows = vec![self.running.clone()];
            self.apply_pricing();
            let _ = write_ledger(&self.repo, &self.req, &self.rows).await;
            self.emit(usage_event(&self.rows)).await;
        }
        let session = self.session_id.clone();
        let end = if self.preempt {
            RunEnd::preempted(session)
        } else if let Some(failure) = self.failure.clone() {
            RunEnd::failed(failure, session)
        } else if self.decided || self.completed {
            RunEnd::success(session)
        } else {
            let code = self
                .sidecar_error
                .as_deref()
                .map_or("sidecar_exit".to_string(), |c| format!("sidecar_{c}"));
            RunEnd::failed(code, session)
        };
        self.log_host(&format!(
            "run ended: {}{}",
            end.status.as_str(),
            end.failure
                .as_deref()
                .map(|f| format!(" ({f})"))
                .unwrap_or_default()
        ));
        if let Err(error) = write_run(
            &self.repo,
            &self.req,
            Some(&end),
            &self.rows,
            Some(self.log_path.clone()),
        )
        .await
        {
            self.log_host(&format!("could not record the run: {error}"));
        }
        self.tx = None;
        control.finish(end);
    }

    fn log_host(&self, text: &str) {
        lock(&self.log).text("host", text);
    }

    async fn emit(&mut self, event: RunnerEvent) {
        lock(&self.log).event(&event);
        let Some(tx) = &self.tx else { return };
        if event.droppable() {
            let _ = tx.try_send(event);
        } else if tx.send(event).await.is_err() {
            self.tx = None;
        }
    }

    async fn control(&mut self, line: Value) {
        let Some(stdin) = self.stdin.as_mut() else {
            return;
        };
        let mut bytes = line.to_string().into_bytes();
        bytes.push(b'\n');
        if stdin.write_all(&bytes).await.is_err() {
            self.stdin = None;
        }
    }

    async fn send_user_message(&mut self, text: &str) {
        if self.stopping.is_some() {
            return;
        }
        let text: String = text.chars().take(MAX_USER_MESSAGE).collect();
        if matches!(&*self.launch, Launch::Agy(_)) {
            self.log_host(&format!(
                "agy takes no notes during a run; not sent: {text}"
            ));
            return;
        }
        self.log_host(&format!("note to the agent: {text}"));
        self.control(json!({"type": "user_message", "text": text}))
            .await;
    }

    async fn fail(&mut self, code: &str, why: &str) {
        self.log_host(why);
        if self.failure.is_none() && !self.preempt {
            self.failure = Some(code.to_string());
        }
        self.begin_stop().await;
    }

    async fn begin_stop(&mut self) {
        if self.stopping.is_some() {
            return;
        }
        if matches!(&*self.launch, Launch::Agy(_)) {
            kill_group(self.pid, Signal::Interrupt);
        }
        self.control(json!({"type": "interrupt"})).await;
        self.stopping = Some((
            Stage::Interrupted,
            Instant::now() + self.config.timings.after_interrupt,
        ));
    }

    async fn next_stage(&mut self, child: &mut Child, pid: Option<u32>) {
        let timings = self.config.timings;
        let next = match self.stopping {
            Some((Stage::Interrupted, _)) => {
                self.control(json!({"type": "close"})).await;
                Some((Stage::Closed, Instant::now() + timings.after_close))
            }
            Some((Stage::Closed, _)) => {
                self.log_host("the sidecar did not stop: terminating it");
                kill_group(pid, Signal::Term);
                Some((Stage::Terminated, Instant::now() + timings.after_term))
            }
            Some((Stage::Terminated, _)) => {
                self.log_host("the sidecar did not stop: killing it");
                kill_group(pid, Signal::Kill);
                let _ = child.start_kill();
                Some((Stage::Killed, Instant::now() + timings.after_term))
            }
            Some((Stage::Killed, _)) => {
                let _ = child.start_kill();
                Some((Stage::Killed, Instant::now() + timings.after_term))
            }
            None => None,
        };
        self.stopping = next;
    }

    async fn on_line(&mut self, line: &str) {
        lock(&self.log).text("stdout", line);
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let value = Value::Object(map);
        if !matches!(&*self.launch, Launch::Agy(_)) {
            return self.on_message(&value).await;
        }
        for said in agy::read_line(&value) {
            match said {
                Said::Message(message) => self.on_message(&message).await,
                Said::Note(note) => self.log_host(&note),
                Said::Failed(code, why) => {
                    if self.stopping.is_none() {
                        self.fail(code, &why).await;
                    }
                }
            }
        }
    }

    async fn on_message(&mut self, value: &Value) {
        match value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "system" => self.on_system(value).await,
            "assistant" => self.on_assistant(value).await,
            "result" => self.on_result(value).await,
            "tandem_permission_request" => self.on_permission(value).await,
            "tandem_decision" => self.on_decision(value).await,
            "tandem_ready"
                if value.get("protocol").and_then(Value::as_u64) != Some(PROTOCOL_VERSION) =>
            {
                self.fail("protocol", "the sidecar speaks another protocol version")
                    .await;
            }
            "tandem_error" => {
                let code = value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let code: String = code
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(40)
                    .collect();
                self.sidecar_error = Some(code);
            }
            _ => {}
        }
    }

    async fn on_system(&mut self, value: &Value) {
        if value.get("subtype").and_then(Value::as_str) != Some("init") {
            return;
        }
        if let Some(session) = value.get("session_id").and_then(Value::as_str) {
            self.session_id = Some(session.chars().take(128).collect());
        }
        let source = value
            .get("apiKeySource")
            .and_then(Value::as_str)
            .unwrap_or("missing");
        let expected = match &*self.launch {
            Launch::Claude => {
                let sign_in = self.req.sign_in.unwrap_or(self.config.sign_in);
                sign_in.api_key_sources()
            }
            Launch::Antigravity(_) => &[KEY_SOURCE],
            Launch::Agy(_) => &[agy::LOGIN],
        };
        if !expected.contains(&source) {
            let why = format!("the agent signed in with {source:?}, not one of {expected:?}");
            self.fail("api_key_source", &why).await;
        }
        let version = value.get("claude_code_version").and_then(Value::as_str);
        let minimum = self
            .config
            .factory_dir
            .parent()
            .and_then(crate::agent_setup::min_claude);
        if let (Some(version), Some(minimum)) = (version, minimum)
            && let Some(hint) = crate::agent_setup::claude_too_old(version, &minimum)
        {
            self.fail("claude_outdated", &hint).await;
        }
    }

    async fn on_assistant(&mut self, value: &Value) {
        let Some(message) = value.get("message") else {
            return;
        };
        let first_sighting = match message.get("id").and_then(Value::as_str) {
            Some(id) => self.seen_messages.insert(id.to_string()),
            None => true,
        };
        if first_sighting {
            if let Some(usage) = message.get("usage") {
                let field = |name: &str| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
                let r = &mut self.running;
                r.input = r.input.saturating_add(field("input_tokens"));
                r.output = r.output.saturating_add(field("output_tokens"));
                r.cache_read = r
                    .cache_read
                    .saturating_add(field("cache_read_input_tokens"));
                r.cache_write = r
                    .cache_write
                    .saturating_add(field("cache_creation_input_tokens"));
            }
            if let Some(budget) = self.req.budget_tokens
                && self.running.total() > budget
            {
                self.fail("budget", "the run used up its token budget")
                    .await;
                return;
            }
        }
        if self.stopping.is_some() {
            return;
        }
        let blocks = message
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
            let input = block.get("input").cloned().unwrap_or(Value::Null);
            let event = self.heartbeat(name, &input);
            self.emit(event).await;
        }
    }

    fn heartbeat(&self, tool: &str, input: &Value) -> RunnerEvent {
        let clip = |text: &str| -> String {
            let safe = redact(text, &self.redaction).into_string();
            safe.chars().take(MAX_ACTIVITY_CHARS).collect()
        };
        let path = ["file_path", "notebook_path", "path"]
            .iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str));
        if let Some(command) = input.get("command").and_then(Value::as_str) {
            return RunnerEvent::Heartbeat {
                activity: clip(&format!("{tool}: {command}")),
                file: None,
            };
        }
        let file = path.map(|p| {
            let p = Path::new(p);
            clip(
                &p.strip_prefix(&self.req.cwd)
                    .unwrap_or(p)
                    .display()
                    .to_string(),
            )
        });
        RunnerEvent::Heartbeat {
            activity: clip(tool),
            file,
        }
    }

    async fn on_result(&mut self, value: &Value) {
        if self.rows.is_empty() {
            self.rows = result_usage(value, &self.req.model);
            if !self.rows.is_empty() {
                self.apply_pricing();
                if let Err(error) = write_ledger(&self.repo, &self.req, &self.rows).await {
                    self.log_host(&format!("could not write the token ledger: {error}"));
                }
                self.emit(usage_event(&self.rows)).await;
            }
        }
        if self.failure.is_some() || self.preempt || self.stopping.is_some() || self.decided {
            return;
        }
        let subtype = value
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_error = value
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_error || subtype != "success" {
            let code = match subtype {
                "error_max_turns" => "max_turns",
                "error_max_budget_usd" => "budget",
                _ => "agent_error",
            };
            self.fail(code, &format!("the agent ended with {subtype:?}"))
                .await;
            return;
        }
        let structured = value
            .get("structured_output")
            .cloned()
            .unwrap_or(Value::Null);
        let event = match self.req.output {
            OutputKind::Completion => {
                CompletionOutput::parse(&structured).map(|o| RunnerEvent::Completed {
                    summary: o.summary,
                    files_changed: o.files_changed,
                })
            }
            OutputKind::Review => {
                ReviewOutput::parse(&structured).map(|o| RunnerEvent::ReviewResult {
                    approved: o.approved,
                    findings: o.findings,
                })
            }
            OutputKind::Text => {
                let text = value
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    Err("the agent returned no text".to_string())
                } else {
                    let summary = text
                        .chars()
                        .take(super::events::MAX_SUMMARY_CHARS)
                        .collect();
                    Ok(RunnerEvent::Completed {
                        summary,
                        files_changed: Vec::new(),
                    })
                }
            }
        };
        match event {
            Ok(event) => {
                self.completed = true;
                self.emit(event).await;
            }
            Err(why) => {
                self.fail(
                    "invalid_output",
                    &format!("the agent's output was refused: {why}"),
                )
                .await
            }
        }
    }

    async fn on_permission(&mut self, value: &Value) {
        let Some(id) = value.get("request_id").and_then(Value::as_str) else {
            return;
        };
        let tool = value
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let input = value.get("input").cloned().unwrap_or(Value::Null);
        let decision = if self.stopping.is_some() {
            Decision::Deny("the run is stopping".into())
        } else {
            match &*self.launch {
                Launch::Claude => self.policy.decide(tool, &input),
                Launch::Antigravity(_) => self.policy.decide_antigravity(tool, &input),
                Launch::Agy(_) => Decision::Deny("agy decides by its own rules".into()),
            }
        };
        let reply = match &decision {
            Decision::Allow => {
                json!({"type": "permission_reply", "request_id": id, "behavior": "allow"})
            }
            Decision::Deny(reason) => {
                json!({"type": "permission_reply", "request_id": id, "behavior": "deny", "message": reason})
            }
        };
        self.log_host(&match &decision {
            Decision::Allow => format!("allowed {tool}"),
            Decision::Deny(reason) => format!("denied {tool}: {reason}"),
        });
        self.control(reply).await;
    }

    async fn on_decision(&mut self, value: &Value) {
        let severity = value
            .get("severity")
            .cloned()
            .and_then(|s| serde_json::from_value::<QuestionSeverity>(s).ok());
        let prompt = value
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let options: Option<Vec<String>> =
            value.get("options").and_then(Value::as_array).map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            });
        let valid_options = options.as_ref().is_some_and(|o| {
            (2..=8).contains(&o.len())
                && o.iter()
                    .all(|t| !t.trim().is_empty() && t.chars().count() <= MAX_DECISION_OPTION)
        });
        let (Some(severity), true, Some(options)) = (severity, valid_options, options) else {
            self.fail("invalid_decision", "the agent asked an invalid decision")
                .await;
            return;
        };
        if prompt.trim().is_empty() || prompt.chars().count() > MAX_DECISION_PROMPT {
            self.fail("invalid_decision", "the agent asked an invalid decision")
                .await;
            return;
        }
        self.decided = true;
        self.emit(RunnerEvent::DecisionRequired {
            severity,
            prompt: prompt.to_string(),
            options,
        })
        .await;
        self.control(json!({"type": "close"})).await;
    }
}

/// Per-model usage from a result message, or one row for the run's model when the
/// result has no per-model figures.
fn result_usage(value: &Value, model: &str) -> Vec<ModelTokens> {
    let number = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64).unwrap_or(0);
    let cost = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .unwrap_or(0.0)
    };
    if let Some(models) = value.get("modelUsage").and_then(Value::as_object)
        && !models.is_empty()
    {
        return models
            .iter()
            .map(|(name, u)| ModelTokens {
                model: name.chars().take(128).collect(),
                input: number(u, "inputTokens"),
                output: number(u, "outputTokens"),
                cache_read: number(u, "cacheReadInputTokens"),
                cache_write: number(u, "cacheCreationInputTokens"),
                cost_usd: cost(u, "costUSD"),
                route: None,
                cost_source: None,
                price_checked_on: None,
            })
            .collect();
    }
    let Some(usage) = value.get("usage") else {
        return Vec::new();
    };
    let row = ModelTokens {
        model: model.to_string(),
        input: number(usage, "input_tokens"),
        output: number(usage, "output_tokens"),
        cache_read: number(usage, "cache_read_input_tokens"),
        cache_write: number(usage, "cache_creation_input_tokens"),
        cost_usd: cost(value, "total_cost_usd"),
        route: None,
        cost_source: None,
        price_checked_on: None,
    };
    if row.total() == 0 && row.cost_usd == 0.0 {
        Vec::new()
    } else {
        vec![row]
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Interrupt,
    Term,
    Kill,
}

/// Signals the sidecar's whole process group, so tools it started stop too.
fn kill_group(pid: Option<u32>, signal: Signal) {
    #[cfg(unix)]
    if let Some(pgid) = pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 1) {
        use nix::sys::signal::{Signal as Sig, killpg};
        let sig = match signal {
            Signal::Interrupt => Sig::SIGINT,
            Signal::Term => Sig::SIGTERM,
            Signal::Kill => Sig::SIGKILL,
        };
        // The sidecar leads its own group, made by `process_group(0)` at spawn.
        let _ = killpg(nix::unistd::Pid::from_raw(pgid), sig);
    }
    #[cfg(not(unix))]
    let _ = (pid, signal);
}
