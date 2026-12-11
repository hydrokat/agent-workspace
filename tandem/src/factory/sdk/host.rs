//! `tandem factory agent-host`: owns one SDK session for one Factory job, renders it into
//! its tmux pane, and talks to the TUI only through files in the job directory.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::adapters::base::{validate_model_for_cli, validate_tool_name};
use crate::factory::events::{reject_if_symlink, set_private_file_mode};
use crate::factory::redact::{RedactContext, redact};
use crate::factory::store::{FactoryStore, write_atomic};
use crate::factory::worker::env::validate_worktree;

use super::auth::{
    SecretLookup, api_key_source_matches, host_env_violations, resolve_credential, session_env,
};
use super::control::{ControlCommand, drain};
use super::session::{
    AgentEvent, AgentSession, NO_WORKTREE_EDITS, PermissionPolicy, PermissionReply, SdkError,
    SessionConfig,
};
use super::status::{
    AgentState, AgentStatus, HEARTBEAT_SECS, MAX_STATUS_TEXT_CHARS, clip, write_status,
};

pub const HOST_FILE: &str = "host.json";
pub const TRANSCRIPT_FILE: &str = "transcript.jsonl";
pub const TRANSCRIPT_CAP_BYTES: u64 = 8 * 1024 * 1024;
pub const HOST_CONFIG_VERSION: u32 = 1;
pub const MAX_TIME_LIMIT_SECS: u64 = 24 * 60 * 60;
const MAX_HOST_FILE_BYTES: u64 = 64 * 1024;
const MAX_PROMPT_FILE_BYTES: u64 = 1024 * 1024;
const INTERRUPT_GRACE: Duration = Duration::from_secs(10);
/// How long a finished turn waits for the next one when a message was sent during it.
const QUEUED_TURN_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostExit {
    Completed,
    Failed,
    Stopped,
    ConfigInvalid,
}

impl HostExit {
    pub fn code(self) -> i32 {
        match self {
            Self::Completed => 0,
            Self::Failed => 2,
            Self::Stopped => 3,
            Self::ConfigInvalid => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub version: u32,
    pub run_id: String,
    pub stage: String,
    pub attempt: u32,
    #[serde(default)]
    pub role: String,
    pub model: String,
    pub read_only: bool,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub disallowed_tools: Vec<String>,
    pub cwd: PathBuf,
    pub prompt_file: PathBuf,
    #[serde(default)]
    pub resume_session_id: Option<String>,
    pub time_limit_secs: u64,
    pub max_turns: u32,
}

impl HostConfig {
    pub fn permission(&self) -> PermissionPolicy {
        PermissionPolicy::Auto
    }

    /// Auto mode approves edits in the working directory, so a read-only stage denies them.
    pub fn disallowed(&self) -> Vec<String> {
        let mut rules = self.disallowed_tools.clone();
        if self.read_only {
            rules.push(NO_WORKTREE_EDITS.to_string());
        }
        rules
    }

    pub fn initial_prompt(&self) -> String {
        format!(
            "Read and execute the task instructions in {}.",
            self.prompt_file.display()
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("invalid agent-host config: {0}")]
    Invalid(String),
}

fn invalid(msg: impl Into<String>) -> HostError {
    HostError::Invalid(msg.into())
}

pub fn write_host_config(job_dir: &Path, config: &HostConfig) -> std::io::Result<()> {
    let path = job_dir.join(HOST_FILE);
    reject_if_symlink(&path).map_err(|e| std::io::Error::other(e.to_string()))?;
    let raw = serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?;
    write_atomic(&path, &raw).map_err(|e| std::io::Error::other(e.to_string()))?;
    set_private_file_mode(&path).map_err(|e| std::io::Error::other(e.to_string()))
}

fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, HostError> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(invalid(format!(
            "{} must be a regular file",
            path.display()
        )));
    }
    if meta.len() > cap {
        return Err(invalid(format!(
            "{} is larger than {cap} bytes",
            path.display()
        )));
    }
    fs::read(path).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

/// Loads `host.json` and re-checks everything tandem wrote, so a tampered job directory
/// cannot widen what the session may do.
pub fn load_host_config(
    store: &FactoryStore,
    workspace: &Path,
    job_dir: &Path,
) -> Result<HostConfig, HostError> {
    let meta = fs::symlink_metadata(job_dir).map_err(|e| invalid(format!("job dir: {e}")))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(invalid("job dir must be a real directory"));
    }
    let runs = store
        .root
        .join("runs")
        .canonicalize()
        .map_err(|e| invalid(format!("factory runs dir: {e}")))?;
    let canon_job = job_dir
        .canonicalize()
        .map_err(|e| invalid(format!("job dir: {e}")))?;
    if !canon_job.starts_with(&runs) || canon_job == runs {
        return Err(invalid("job dir must be inside the factory store"));
    }

    let raw = read_capped(&canon_job.join(HOST_FILE), MAX_HOST_FILE_BYTES)?;
    let config: HostConfig =
        serde_json::from_slice(&raw).map_err(|e| invalid(format!("host.json: {e}")))?;
    if config.version != HOST_CONFIG_VERSION {
        return Err(invalid(format!(
            "unsupported host.json version {}",
            config.version
        )));
    }
    validate_model_for_cli("claude", &config.model).map_err(|e| invalid(format!("model: {e}")))?;
    for tool in config.allowed_tools.iter().chain(&config.disallowed_tools) {
        validate_tool_name(tool).map_err(|e| invalid(e.to_string()))?;
        if tool.contains(',') {
            return Err(invalid(format!("tool {tool:?} is not allowed")));
        }
    }
    if config.time_limit_secs == 0 || config.time_limit_secs > MAX_TIME_LIMIT_SECS {
        return Err(invalid(format!(
            "time_limit_secs must be 1..={MAX_TIME_LIMIT_SECS}"
        )));
    }
    let cwd = validate_worktree(workspace, &config.cwd)
        .map_err(|e| invalid(format!("cwd {}: {}", e.path.display(), e.reason)))?;
    let prompt = config
        .prompt_file
        .canonicalize()
        .map_err(|e| invalid(format!("prompt file: {e}")))?;
    if !prompt.starts_with(&canon_job) {
        return Err(invalid("prompt file must be inside the job dir"));
    }
    read_capped(&prompt, MAX_PROMPT_FILE_BYTES)?;
    let mut checked = SessionConfig::new(cwd.clone(), config.model.clone());
    checked.max_turns = config.max_turns;
    checked.resume_session_id = config.resume_session_id.clone();
    checked.validate().map_err(|e| invalid(e.to_string()))?;
    Ok(HostConfig {
        cwd,
        prompt_file: prompt,
        ..config
    })
}

pub trait Clock {
    fn elapsed(&self) -> Duration;
    fn now(&self) -> f64;
}

pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
    fn now(&self) -> f64 {
        crate::factory::store::current_time()
    }
}

pub struct HostDeps<'a> {
    pub session: &'a mut dyn AgentSession,
    pub lookup: &'a dyn SecretLookup,
    pub host_env: BTreeMap<String, String>,
    pub out: &'a mut dyn Write,
    pub clock: &'a dyn Clock,
    pub poll: Duration,
}

pub fn append_transcript(path: &Path, line: &str, cap: u64) -> std::io::Result<()> {
    reject_if_symlink(path).map_err(|e| std::io::Error::other(e.to_string()))?;
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size + line.len() as u64 + 1 > cap {
        let rotated = path.with_extension("1.jsonl");
        reject_if_symlink(&rotated).map_err(|e| std::io::Error::other(e.to_string()))?;
        fs::rename(path, &rotated).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let _ = set_private_file_mode(path);
    writeln!(file, "{line}")
}

struct Host<'a, 'd> {
    deps: &'a mut HostDeps<'d>,
    store: &'a FactoryStore,
    run_id: String,
    job_id: String,
    job_dir: PathBuf,
    status: AgentStatus,
    redact: RedactContext,
    last_written: f64,
}

impl Host<'_, '_> {
    fn save(&mut self) {
        self.status.updated_at = self.deps.clock.now();
        self.last_written = self.status.updated_at;
        let _ = write_status(&self.job_dir, &self.status);
    }

    fn heartbeat(&mut self) {
        if self.deps.clock.now() - self.last_written >= HEARTBEAT_SECS {
            self.save();
        }
    }

    fn clean(&self, text: &str) -> String {
        crate::sanitize::clean(redact(text, &self.redact).as_str())
    }

    fn line(&mut self, glyph: &str, text: &str) {
        let text = self.clean(text);
        let _ = writeln!(self.deps.out, "{glyph} {text}");
        let _ = self.deps.out.flush();
    }

    fn record(&mut self, kind: &str, detail: &str) {
        let entry = serde_json::json!({
            "ts": self.deps.clock.now(),
            "kind": kind,
            "detail": self.clean(detail),
        });
        let _ = append_transcript(
            &self.job_dir.join(TRANSCRIPT_FILE),
            &entry.to_string(),
            TRANSCRIPT_CAP_BYTES,
        );
    }

    fn set_state(&mut self, state: AgentState) {
        if self.status.state != state {
            self.status.state = state;
            self.save();
        }
    }

    fn audit_session(&self, phase: &str) {
        let data = crate::factory::machine::EventData::AgentSdkSession {
            run: self.run_id.clone(),
            job: self.job_id.clone(),
            phase: phase.to_string(),
            state: self.status.state.label().to_string(),
            auth_mode: self.status.auth_mode.as_str().to_string(),
            session_id: self.status.session_id.clone(),
        };
        let actor = crate::factory::model::Actor {
            kind: crate::factory::model::ActorKind::System,
            id: "agent-host".to_string(),
        };
        let _ = super::audit::record_agent_event(self.store, &self.run_id, &actor, &data);
    }

    fn finish(&mut self, state: AgentState, error: Option<String>) -> HostExit {
        let _ = self.deps.session.close();
        super::control::clear(&self.job_dir);
        if let Some(e) = &error {
            let e = self.clean(e);
            self.line("✗", &format!("{}: {e}", state.label()));
            self.record("error", &e);
            self.status.error = Some(clip(&e, MAX_STATUS_TEXT_CHARS));
        }
        self.status.state = state;
        self.save();
        self.audit_session("finished");
        match state {
            AgentState::Completed => HostExit::Completed,
            AgentState::Stopped | AgentState::Interrupted => HostExit::Stopped,
            _ => HostExit::Failed,
        }
    }
}

pub fn run(
    store: &FactoryStore,
    workspace: &Path,
    job_dir: &Path,
    deps: &mut HostDeps<'_>,
) -> HostExit {
    let config = match load_host_config(store, workspace, job_dir) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(deps.out, "✗ {}", crate::sanitize::clean(&e.to_string()));
            return HostExit::ConfigInvalid;
        }
    };
    let settings = store.settings().unwrap_or_default();
    let mode = settings.claude_auth_mode;
    let now = deps.clock.now();
    let mut host = Host {
        store,
        run_id: config.run_id.clone(),
        job_id: crate::factory::broker::job::correlation_id(
            &config.run_id,
            &config.stage,
            config.attempt,
        ),
        job_dir: job_dir.to_path_buf(),
        status: AgentStatus::new(&config.model, mode, now),
        redact: RedactContext::from_env(),
        last_written: now,
        deps,
    };
    host.save();
    let _ = writeln!(
        host.deps.out,
        "── tandem agent-host · {} {}·{} · claude {} · auth: {} ──",
        config.run_id,
        config.stage,
        config.attempt,
        config.model,
        mode.label()
    );

    let leaked = host_env_violations(mode, &host.deps.host_env);
    if !leaked.is_empty() {
        return host.finish(
            AgentState::Failed,
            Some(format!(
                "subscription mode refuses to start while {} is set in the host environment",
                leaked.join(", ")
            )),
        );
    }
    let credential = match resolve_credential(&settings, host.deps.lookup) {
        Ok(c) => c,
        Err(e) => return host.finish(AgentState::Failed, Some(e.to_string())),
    };
    if let Some((_, src)) = &credential {
        host.line("▸", &format!("API key from {}", src.describe()));
    }

    let mut session_cfg = SessionConfig::new(config.cwd.clone(), config.model.clone());
    session_cfg.allowed_tools = config.allowed_tools.clone();
    session_cfg.disallowed_tools = config.disallowed();
    session_cfg.permission = config.permission();
    session_cfg.resume_session_id = config.resume_session_id.clone();
    session_cfg.max_turns = config.max_turns;
    session_cfg.env = session_env(mode, credential.as_ref().map(|(c, _)| c));
    drop(credential);

    if let Err(e) = host
        .deps
        .session
        .start(&session_cfg, &config.initial_prompt())
    {
        return host.finish(AgentState::Failed, Some(e.to_string()));
    }
    session_cfg.env.clear();
    host.set_state(AgentState::Running);

    let limit = Duration::from_secs(config.time_limit_secs);
    let mut interrupt_pending = false;
    let mut deadline_hit_at: Option<Duration> = None;
    let mut turn_active = true;
    let mut message_in_turn = false;
    let mut settling: Option<(Duration, AgentState, Option<String>)> = None;
    loop {
        for cmd in drain(&host.job_dir) {
            match cmd {
                ControlCommand::Stop => {
                    host.line("■", "stop requested");
                    host.record("control", "stop");
                    return host.finish(AgentState::Stopped, None);
                }
                ControlCommand::Interrupt => {
                    host.line("‖", "interrupt requested");
                    host.record("control", "interrupt");
                    if turn_active && host.deps.session.interrupt().is_ok() {
                        interrupt_pending = true;
                        host.set_state(AgentState::Interrupted);
                    }
                }
                ControlCommand::Message { text } => {
                    host.line(
                        "✉",
                        &format!("inbox: {}", clip(&text, MAX_STATUS_TEXT_CHARS)),
                    );
                    host.record("inbox_message", &text);
                    if let Err(e) = host.deps.session.send(&text) {
                        return host.finish(AgentState::Failed, Some(e.to_string()));
                    }
                    message_in_turn |= settling.take().is_some() || turn_active;
                    turn_active = true;
                    host.set_state(AgentState::Running);
                }
                ControlCommand::Permission { .. } => {}
            }
        }

        let elapsed = host.deps.clock.elapsed();
        if let Some((since, state, error)) = &settling
            && elapsed.saturating_sub(*since) >= QUEUED_TURN_GRACE
        {
            let (state, error) = (*state, error.clone());
            return host.finish(state, error);
        }
        match deadline_hit_at {
            None if elapsed >= limit => {
                deadline_hit_at = Some(elapsed);
                host.line("⏱", "time limit reached; interrupting");
                let _ = host.deps.session.interrupt();
            }
            Some(at) if elapsed.saturating_sub(at) >= INTERRUPT_GRACE => {
                return host.finish(
                    AgentState::Stopped,
                    Some(format!("time limit of {}s reached", config.time_limit_secs)),
                );
            }
            _ => {}
        }

        let event = match host.deps.session.next_event(host.deps.poll) {
            Ok(Some(ev)) => ev,
            Ok(None) => {
                host.heartbeat();
                continue;
            }
            Err(SdkError::Closed) => {
                if let Some((_, state, error)) = settling.take() {
                    return host.finish(state, error);
                }
                return match host.status.state {
                    AgentState::Completed => host.finish(AgentState::Completed, None),
                    AgentState::AwaitingInput | AgentState::Interrupted => {
                        host.finish(AgentState::Stopped, None)
                    }
                    _ => host.finish(
                        AgentState::Failed,
                        Some("session ended before a result".to_string()),
                    ),
                };
            }
            Err(e) => return host.finish(AgentState::Failed, Some(e.to_string())),
        };

        match event {
            AgentEvent::Init {
                session_id,
                model,
                api_key_source,
                permission_mode,
            } => {
                if !api_key_source_matches(mode, api_key_source.as_deref()) {
                    return host.finish(
                        AgentState::Failed,
                        Some(format!(
                            "auth mismatch: Factory is set to {} but the CLI reported apiKeySource {}",
                            mode.label(),
                            api_key_source.as_deref().unwrap_or("none")
                        )),
                    );
                }
                host.line(
                    "▸",
                    &format!(
                        "session {} started ({})",
                        clip(&session_id, 8),
                        model.as_deref().unwrap_or(&config.model)
                    ),
                );
                if permission_mode.is_some_and(|m| m != PermissionPolicy::Auto.as_str()) {
                    let notice = "auto mode is not available for this model or is turned off \
                                  in Claude settings; only the stage's granted tools run";
                    host.line("!", notice);
                    host.record("notice", notice);
                }
                (turn_active, settling) = (true, None);
                if host.status.session_id.as_deref() != Some(session_id.as_str()) {
                    host.record("init", &session_id);
                    host.status.session_id = Some(session_id);
                    host.save();
                    host.audit_session("started");
                }
            }
            AgentEvent::AssistantText(text) => {
                (turn_active, settling) = (true, None);
                host.line("◆", &clip(&text, 400));
                host.record("assistant", &text);
                host.status.last_text = Some(host.clean(&clip(&text, MAX_STATUS_TEXT_CHARS)));
                host.set_state(AgentState::Running);
                host.heartbeat();
            }
            AgentEvent::ToolUse { name, summary } => {
                (turn_active, settling) = (true, None);
                let label = format!("{name} {summary}");
                host.line("⚙", &format!("tool {label}"));
                host.record("tool", &label);
                host.status.last_tool = Some(host.clean(&clip(&label, MAX_STATUS_TEXT_CHARS)));
                host.set_state(AgentState::Running);
                host.heartbeat();
            }
            AgentEvent::ToolResult { is_error } => {
                if is_error {
                    host.record("tool_error", "");
                }
                host.heartbeat();
            }
            AgentEvent::Result {
                session_id,
                subtype,
                is_error,
                num_turns,
                cost_usd,
                input_tokens,
                output_tokens,
            } => {
                host.status.session_id = Some(session_id);
                host.status.turns = host.status.turns.saturating_add(num_turns);
                host.status.cost_usd = cost_usd.or(host.status.cost_usd);
                host.status.input_tokens = sum(host.status.input_tokens, input_tokens);
                host.status.output_tokens = sum(host.status.output_tokens, output_tokens);
                host.record("result", &subtype);
                let summary = format!(
                    "{} · {} turns · {} · {} in / {} out",
                    subtype,
                    host.status.turns,
                    host.status
                        .cost_usd
                        .map_or("cost n/a".to_string(), |c| format!("${c:.2}")),
                    host.status.input_tokens.unwrap_or(0),
                    host.status.output_tokens.unwrap_or(0)
                );
                turn_active = false;
                let queued = std::mem::take(&mut message_in_turn);
                if interrupt_pending && deadline_hit_at.is_none() {
                    interrupt_pending = false;
                    host.line(
                        "‖",
                        &format!("interrupted · {summary}; waiting for a message"),
                    );
                    host.set_state(AgentState::AwaitingInput);
                } else if deadline_hit_at.is_some() {
                    return host.finish(
                        AgentState::Stopped,
                        Some(format!("time limit of {}s reached", config.time_limit_secs)),
                    );
                } else {
                    let (state, error) = if is_error {
                        (AgentState::Failed, Some(summary))
                    } else {
                        host.line("✓", &format!("completed · {summary}"));
                        (AgentState::Completed, None)
                    };
                    if !queued {
                        return host.finish(state, error);
                    }
                    settling = Some((host.deps.clock.elapsed(), state, error));
                }
            }
            AgentEvent::Error(e) => {
                host.record("error", &e);
                host.line("!", &e);
                host.heartbeat();
            }
            AgentEvent::PermissionRequest {
                request_id, tool, ..
            } => {
                host.line("✗", &format!("denied {tool}: workers cannot prompt"));
                host.record("permission_denied", &tool);
                let reply = PermissionReply::Deny {
                    message: "Factory workers cannot ask for permission".to_string(),
                };
                if let Err(e) = host.deps.session.respond_permission(&request_id, reply) {
                    return host.finish(AgentState::Failed, Some(e.to_string()));
                }
            }
            AgentEvent::PermissionCancelled { .. } | AgentEvent::Other { .. } => host.heartbeat(),
        }
    }
}

fn sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
    }
}
