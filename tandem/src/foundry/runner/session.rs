//! Runs one worker session per agent slot inside a task worktree, records the run
//! (tokens, cost, redacted log), and stops it on request, on timeout or on dismissal.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::runtime::Handle;
use tokio::time::sleep;

use crate::factory::redact::{RedactContext, redact};
use crate::factory::sdk::claude_sdk::ClaudeSdkSession;
use crate::factory::sdk::host::append_transcript;
use crate::factory::sdk::session::NO_WORKTREE_EDITS;
use crate::factory::sdk::{
    AgentEvent, AgentSession, PermissionPolicy, PermissionReply, SdkError, SessionConfig,
};
use crate::foundry::orchestrator::contract::BEHAVIORAL_CONTRACT;
use crate::foundry::orchestrator::preempt::WorkerControl;
use crate::foundry::orchestrator::state_machine::OrchestratorError;
#[cfg(unix)]
use crate::foundry::store::ipc::IpcServer;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::store::{FoundryDb, FoundryDbError};

pub const JOB_TIMEOUT: Duration = Duration::from_secs(3600);
pub const LOG_CAP_BYTES: u64 = 8 * 1024 * 1024;
const TERMINATE_WAIT: Duration = Duration::from_secs(10);
const MAX_PROMPT_FIELD: usize = 500;
const DEFAULT_MODEL: &str = "claude-sonnet-4-6";

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("working directory refused: {0}")]
    Cwd(String),
    #[error("slot {0} has been dismissed and must be woken first")]
    SlotTerminated(u32),
    #[error("slot {0} already has a worker")]
    SlotBusy(u32),
    #[error("no agent slot {0}")]
    NoSuchSlot(u32),
    #[error("no task {0}")]
    NoSuchTask(String),
    #[error("storage: {0}")]
    Storage(String),
    #[error("session: {0}")]
    Session(String),
}

fn storage(error: FoundryDbError) -> RunnerError {
    RunnerError::Storage(error.to_string())
}

/// Opens a fresh agent session. Production hands out Claude SDK sessions; tests
/// hand out scripted ones.
pub trait SessionFactory: Send + Sync {
    fn open(&self) -> Box<dyn AgentSession + Send>;
}

/// Sessions backed by the Claude CLI.
pub struct ClaudeSessions;

impl SessionFactory for ClaudeSessions {
    fn open(&self) -> Box<dyn AgentSession + Send> {
        Box::new(ClaudeSdkSession::new())
    }
}

/// How a worker reaches the Foundry store: a socket and a per-slot token.
pub trait SlotAccess: Send + Sync {
    fn socket(&self) -> PathBuf;
    fn issue(&self, slot: u32) -> String;
    fn revoke(&self, slot: u32);
}

#[cfg(unix)]
impl SlotAccess for IpcServer {
    fn socket(&self) -> PathBuf {
        self.path().to_path_buf()
    }

    fn issue(&self, slot: u32) -> String {
        self.register_slot(slot)
    }

    fn revoke(&self, slot: u32) {
        self.revoke_slot(slot);
    }
}

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub job_timeout: Duration,
    pub poll: Duration,
    pub model: String,
    pub cli_path: Option<PathBuf>,
    pub log_cap: u64,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            job_timeout: JOB_TIMEOUT,
            poll: Duration::from_millis(200),
            model: DEFAULT_MODEL.to_string(),
            cli_path: None,
            log_cap: LOG_CAP_BYTES,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkerSpec {
    pub slot: u32,
    pub task: String,
    pub worktree: PathBuf,
    /// Reviewers and the like read the tree but never change it.
    pub read_only: bool,
    /// Answered questions as (question, answer).
    pub answers: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    pub run_id: String,
    /// `DONE`, `FAILED`, `TIMED_OUT` or `TERMINATED`.
    pub status: String,
    pub tokens_used: u64,
    pub cost_usd: f64,
    /// The permission mode the session reported when it was not `auto`.
    pub permission_fallback: Option<String>,
}

#[derive(Default)]
struct Control {
    stop: AtomicBool,
    interrupt: AtomicBool,
    outbox: Mutex<Vec<String>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct WorkerRunner<D: FoundryDb> {
    repo: Repo<D>,
    sync: Arc<MarkdownSync<D>>,
    factory_dir: PathBuf,
    sessions: Arc<dyn SessionFactory>,
    access: Option<Arc<dyn SlotAccess>>,
    config: RunnerConfig,
    live: Mutex<HashMap<u32, Arc<Control>>>,
}

/// The worktree must be a real directory directly under `<factory>/worktrees`.
fn pin_worktree(factory_dir: &Path, cwd: &Path) -> Result<PathBuf, RunnerError> {
    let refuse = |reason: &str| Err(RunnerError::Cwd(format!("{}: {reason}", cwd.display())));
    if !cwd.is_absolute() {
        return refuse("not an absolute path");
    }
    let root = factory_dir.join("worktrees");
    match fs::symlink_metadata(&root) {
        Ok(meta) if meta.is_dir() => {}
        _ => return refuse("the worktrees root is not a real directory"),
    }
    match fs::symlink_metadata(cwd) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return refuse("not a real directory"),
        Err(error) => return refuse(&error.to_string()),
    }
    let (Ok(root), Ok(canonical)) = (root.canonicalize(), cwd.canonicalize()) else {
        return refuse("cannot be resolved");
    };
    if canonical.parent() != Some(root.as_path()) {
        return refuse("not a worktree under .factory/worktrees");
    }
    Ok(canonical)
}

fn one_line(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_PROMPT_FIELD)
        .collect()
}

fn build_prompt(task: &TaskRecord, spec: &WorkerSpec) -> String {
    let mut prompt = format!(
        "{BEHAVIORAL_CONTRACT}\n\nTask: {} ({})\nWork only inside the current directory, your task worktree.\n",
        task.id,
        one_line(&task.title)
    );
    if !task.owned_paths.is_empty() {
        prompt.push_str("Paths you own:\n");
        for path in &task.owned_paths {
            prompt.push_str(&format!("- {}\n", one_line(path)));
        }
    }
    if !spec.answers.is_empty() {
        prompt.push_str("Answered questions:\n");
        for (question, answer) in &spec.answers {
            prompt.push_str(&format!(
                "- Q: {}\n  A: {}\n",
                one_line(question),
                one_line(answer)
            ));
        }
    }
    prompt.push_str(
        "Report progress with `tandem foundry act tick|status` and nothing else; do not narrate.\n",
    );
    prompt
}

struct Drive {
    status: &'static str,
    tokens: u64,
    cost: f64,
    fallback: Option<String>,
}

struct Job {
    session: Box<dyn AgentSession + Send>,
    config: SessionConfig,
    prompt: String,
    control: Arc<Control>,
    timeout: Duration,
    poll: Duration,
    log_path: PathBuf,
    log_cap: u64,
    run_id: String,
}

impl Job {
    fn log(&self, redaction: &RedactContext, line: &str) {
        let clean = redact(line, redaction).into_string();
        let entry = json!({ "at": now(), "line": clean }).to_string();
        let _ = append_transcript(&self.log_path, &entry, self.log_cap);
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn describe(event: &AgentEvent) -> Option<String> {
    match event {
        AgentEvent::AssistantText(text) => Some(format!("text: {text}")),
        AgentEvent::ToolUse { name, summary } => Some(format!("tool: {name} {summary}")),
        AgentEvent::ToolResult { is_error: true } => Some("tool result: error".to_string()),
        AgentEvent::Error(error) => Some(format!("error: {error}")),
        _ => None,
    }
}

/// Blocking: the session API is synchronous. Runs on a blocking thread.
fn drive<D: FoundryDb>(mut job: Job, repo: &Repo<D>, handle: &Handle) -> Drive {
    let redaction = RedactContext::from_env();
    let mut out = Drive {
        status: "DONE",
        tokens: 0,
        cost: 0.0,
        fallback: None,
    };
    if let Err(error) = job.session.start(&job.config, &job.prompt) {
        job.log(&redaction, &format!("start failed: {error}"));
        out.status = "FAILED";
        let _ = job.session.close();
        return out;
    }
    let deadline = Instant::now() + job.timeout;
    loop {
        if job.control.stop.load(Ordering::SeqCst) {
            out.status = "TERMINATED";
            break;
        }
        if Instant::now() >= deadline {
            out.status = "TIMED_OUT";
            let _ = job.session.interrupt();
            break;
        }
        let queued: Vec<String> = std::mem::take(&mut *locked(&job.control.outbox));
        for note in queued {
            let _ = job.session.send(&note);
        }
        if job.control.interrupt.swap(false, Ordering::SeqCst) {
            let _ = job.session.interrupt();
        }
        let event = match job.session.next_event(job.poll) {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(SdkError::Closed) => break,
            Err(error) => {
                job.log(&redaction, &format!("session failed: {error}"));
                out.status = "FAILED";
                break;
            }
        };
        if job.control.stop.load(Ordering::SeqCst) {
            out.status = "TERMINATED";
            break;
        }
        if let Some(line) = describe(&event) {
            job.log(&redaction, &line);
        }
        match event {
            AgentEvent::Init {
                permission_mode: Some(mode),
                ..
            } if mode != PermissionPolicy::Auto.as_str() => out.fallback = Some(mode),
            AgentEvent::Error(_) => out.status = "FAILED",
            AgentEvent::PermissionRequest { request_id, .. } => {
                let _ = job.session.respond_permission(
                    &request_id,
                    PermissionReply::Deny {
                        message: "this worker never waits on a permission prompt".to_string(),
                    },
                );
            }
            AgentEvent::Result {
                is_error,
                cost_usd,
                input_tokens,
                output_tokens,
                ..
            } => {
                out.tokens += input_tokens.unwrap_or(0) + output_tokens.unwrap_or(0);
                out.cost += cost_usd.unwrap_or(0.0);
                if is_error {
                    out.status = "FAILED";
                }
                let (tokens, cost) = (out.tokens, out.cost);
                let _ = handle.block_on(repo.update::<WorkerRunRecord>(&job.run_id, move |run| {
                    run.tokens_used = tokens;
                    run.cost_usd = cost;
                }));
            }
            _ => {}
        }
    }
    let _ = job.session.close();
    out
}

impl<D: FoundryDb> WorkerRunner<D> {
    pub fn new(
        repo: Repo<D>,
        sync: Arc<MarkdownSync<D>>,
        factory_dir: PathBuf,
        sessions: Arc<dyn SessionFactory>,
        access: Option<Arc<dyn SlotAccess>>,
        config: RunnerConfig,
    ) -> Self {
        Self {
            repo,
            sync,
            factory_dir,
            sessions,
            access,
            config,
            live: Mutex::new(HashMap::new()),
        }
    }

    async fn slot(&self, index: u32) -> Result<AgentSlot, RunnerError> {
        self.repo
            .get::<AgentSlot>(&format!("slot-{index}"))
            .await
            .map_err(storage)?
            .ok_or(RunnerError::NoSuchSlot(index))
    }

    fn session_config(
        &self,
        spec: &WorkerSpec,
        cwd: PathBuf,
        token: Option<(PathBuf, String)>,
    ) -> SessionConfig {
        let mut config = SessionConfig::new(cwd, self.config.model.clone());
        config.cli_path = self.config.cli_path.clone();
        config.permission = PermissionPolicy::Auto;
        config.permission_prompts = false;
        if spec.read_only {
            config.disallowed_tools = vec![NO_WORKTREE_EDITS.to_string()];
        }
        config
            .tandem_env
            .insert("TANDEM_ROLE".into(), "worker".into());
        config
            .tandem_env
            .insert("TANDEM_SLOT".into(), spec.slot.to_string());
        config
            .tandem_env
            .insert("TANDEM_TASK".into(), spec.task.clone());
        if let Some((socket, token)) = token {
            config
                .tandem_env
                .insert("TANDEM_FOUNDRY_SOCKET".into(), socket.display().to_string());
            config
                .tandem_env
                .insert("TANDEM_FOUNDRY_TOKEN".into(), token);
        }
        config
    }

    /// Runs the task in `spec.worktree` to the end of its session and records it.
    pub async fn run_worker(&self, spec: WorkerSpec) -> Result<RunOutcome, RunnerError> {
        let slot = self.slot(spec.slot).await?;
        let task = self
            .repo
            .get::<TaskRecord>(&spec.task)
            .await
            .map_err(storage)?
            .ok_or_else(|| RunnerError::NoSuchTask(spec.task.clone()))?;
        if slot.status == SlotStatus::TerminatedQuarters {
            return Err(RunnerError::SlotTerminated(spec.slot));
        }
        let cwd = pin_worktree(&self.factory_dir, &spec.worktree)?;

        let control = Arc::new(Control::default());
        {
            let mut live = locked(&self.live);
            if live.contains_key(&spec.slot) {
                return Err(RunnerError::SlotBusy(spec.slot));
            }
            live.insert(spec.slot, control.clone());
        }
        let result = self.run_registered(&spec, &task, cwd, control).await;
        locked(&self.live).remove(&spec.slot);
        result
    }

    async fn run_registered(
        &self,
        spec: &WorkerSpec,
        task: &TaskRecord,
        cwd: PathBuf,
        control: Arc<Control>,
    ) -> Result<RunOutcome, RunnerError> {
        let task_id = spec.task.clone();
        let mut started = false;
        self.repo
            .update::<AgentSlot>(&format!("slot-{}", spec.slot), |slot| {
                if slot.status != SlotStatus::TerminatedQuarters {
                    slot.status = SlotStatus::Working;
                    slot.current_task = Some(task_id.clone());
                    slot.pid = None;
                    started = true;
                }
            })
            .await
            .map_err(storage)?;
        if !started {
            return Err(RunnerError::SlotTerminated(spec.slot));
        }
        let outcome = self.run_started(spec, task, cwd, control).await;
        if outcome.is_err() {
            if let Some(access) = &self.access {
                access.revoke(spec.slot);
            }
            let _ = self
                .repo
                .update::<AgentSlot>(&format!("slot-{}", spec.slot), |slot| {
                    slot.current_task = None;
                    if slot.status == SlotStatus::Working {
                        slot.status = SlotStatus::IdlePub;
                    }
                })
                .await;
        }
        outcome
    }

    /// Everything after the slot is marked working; a failure here is cleaned up by
    /// the caller.
    async fn run_started(
        &self,
        spec: &WorkerSpec,
        task: &TaskRecord,
        cwd: PathBuf,
        control: Arc<Control>,
    ) -> Result<RunOutcome, RunnerError> {
        let worktree = cwd.display().to_string();
        self.repo
            .update::<TaskRecord>(&spec.task, |record| {
                record.status = TaskStatus::InProgress;
                record.worktree_path = Some(worktree);
            })
            .await
            .map_err(storage)?;

        let run_id = format!("run-{}", uuid::Uuid::new_v4().simple());
        let log_path = self
            .factory_dir
            .join("logs")
            .join(format!("{run_id}.jsonl"));
        crate::foundry::store::private_dir(&self.factory_dir.join("logs")).map_err(storage)?;
        self.repo
            .put(WorkerRunRecord {
                id: run_id.clone(),
                task: spec.task.clone(),
                sprint: task.sprint.clone(),
                runner_type: RunnerType::LocalWorktree,
                external_run_id: None,
                status: "RUNNING".to_string(),
                tokens_used: 0,
                cost_usd: 0.0,
                log_path: Some(log_path.display().to_string()),
                failure_kind: None,
            })
            .await
            .map_err(storage)?;

        let token = self
            .access
            .as_ref()
            .map(|access| (access.socket(), access.issue(spec.slot)));
        let job = Job {
            session: self.sessions.open(),
            config: self.session_config(spec, cwd, token),
            prompt: build_prompt(task, spec),
            control: control.clone(),
            timeout: self.config.job_timeout,
            poll: self.config.poll,
            log_path: log_path.clone(),
            log_cap: self.config.log_cap,
            run_id: run_id.clone(),
        };
        let (repo, handle) = (self.repo.clone(), Handle::current());
        let driven = tokio::task::spawn_blocking(move || drive(job, &repo, &handle))
            .await
            .map_err(|error| RunnerError::Session(error.to_string()))?;
        if let Some(access) = &self.access {
            access.revoke(spec.slot);
        }
        self.finish(spec, &run_id, &driven, control.stop.load(Ordering::SeqCst))
            .await?;
        Ok(RunOutcome {
            run_id,
            status: driven.status.to_string(),
            tokens_used: driven.tokens,
            cost_usd: driven.cost,
            permission_fallback: driven.fallback,
        })
    }

    async fn finish(
        &self,
        spec: &WorkerSpec,
        run_id: &str,
        driven: &Drive,
        stopped: bool,
    ) -> Result<(), RunnerError> {
        let (status, tokens, cost) = (driven.status, driven.tokens, driven.cost);
        self.repo
            .update::<WorkerRunRecord>(run_id, move |run| {
                run.status = status.to_string();
                run.tokens_used = tokens;
                run.cost_usd = cost;
            })
            .await
            .map_err(storage)?;
        let task_id = spec.task.clone();
        self.repo
            .update::<AgentSlot>(&format!("slot-{}", spec.slot), |slot| {
                slot.current_task = None;
                slot.pid = None;
                slot.last_task = Some(task_id);
                slot.status = if stopped || slot.status == SlotStatus::TerminatedQuarters {
                    SlotStatus::TerminatedQuarters
                } else if slot.status == SlotStatus::PausedHotfix {
                    SlotStatus::PausedHotfix
                } else {
                    SlotStatus::IdlePub
                };
            })
            .await
            .map_err(storage)?;
        if let Some(mode) = &driven.fallback {
            self.repo
                .audit(
                    system_actor(),
                    "worker.permission_fallback",
                    run_id,
                    json!({ "mode": mode, "task": spec.task, "slot": spec.slot }),
                )
                .await
                .map_err(storage)?;
        }
        if let Err(error) = self.sync.sync_all().await {
            self.repo
                .audit(
                    system_actor(),
                    "worker.reconcile_failed",
                    run_id,
                    json!({ "error": error.to_string(), "task": spec.task }),
                )
                .await
                .map_err(storage)?;
        }
        Ok(())
    }

    /// Dismisses the slot: stops its worker, clears its process and refuses further
    /// work until `wake_slot`. Anything the session emits after this is dropped.
    pub async fn terminate_slot(&self, index: u32) -> Result<(), RunnerError> {
        self.slot(index).await?;
        let control = locked(&self.live).get(&index).cloned();
        if let Some(control) = &control {
            control.stop.store(true, Ordering::SeqCst);
        }
        self.repo
            .update::<AgentSlot>(&format!("slot-{index}"), |slot| {
                slot.status = SlotStatus::TerminatedQuarters;
                slot.pid = None;
                if control.is_none() {
                    slot.current_task = None;
                }
            })
            .await
            .map_err(storage)?;
        let deadline = Instant::now() + TERMINATE_WAIT;
        while locked(&self.live).contains_key(&index) && Instant::now() < deadline {
            sleep(Duration::from_millis(10)).await;
        }
        if let Some(access) = &self.access {
            access.revoke(index);
        }
        Ok(())
    }

    /// Lets a dismissed slot take work again. Any other slot is left as it is.
    pub async fn wake_slot(&self, index: u32) -> Result<(), RunnerError> {
        self.slot(index).await?;
        self.repo
            .update::<AgentSlot>(&format!("slot-{index}"), |slot| {
                if slot.status == SlotStatus::TerminatedQuarters {
                    slot.status = SlotStatus::WakingUp;
                }
            })
            .await
            .map_err(storage)?;
        Ok(())
    }

    fn control_for(&self, slot: &AgentSlot) -> Result<Arc<Control>, OrchestratorError> {
        locked(&self.live)
            .get(&slot.slot_index)
            .cloned()
            .ok_or_else(|| {
                OrchestratorError::NotReady(format!(
                    "slot {} has no running worker",
                    slot.slot_index
                ))
            })
    }
}

fn system_actor() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "runner".to_string(),
    }
}

impl<D: FoundryDb> WorkerControl for WorkerRunner<D> {
    fn request_checkpoint(&self, slot: &AgentSlot, task: &str) -> Result<(), OrchestratorError> {
        let control = self.control_for(slot)?;
        locked(&control.outbox).push(format!(
            "Hotfix preemption. Save your work in this worktree now, commit nothing, then run \
             `tandem foundry act msg --to 0 --kind status_note --payload '{{\"checkpoint\":\"{task}\"}}'` and stop."
        ));
        Ok(())
    }

    fn interrupt(&self, slot: &AgentSlot) -> Result<(), OrchestratorError> {
        let control = self.control_for(slot)?;
        control.interrupt.store(true, Ordering::SeqCst);
        Ok(())
    }
}
