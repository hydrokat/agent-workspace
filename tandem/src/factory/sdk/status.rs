use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::factory::events::{reject_if_symlink, set_private_file_mode};
use crate::factory::store::write_atomic;

use super::auth::ClaudeAuthMode;

pub const STATUS_FILE: &str = "status.json";
pub const HEARTBEAT_SECS: f64 = 5.0;
pub const STALE_AFTER_SECS: f64 = 20.0;
const MAX_STATUS_BYTES: u64 = 64 * 1024;
pub const MAX_STATUS_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Starting,
    Running,
    /// A chat session waiting for the user's next message.
    Idle,
    AwaitingInput,
    Completed,
    Failed,
    Interrupted,
    Stopped,
}

impl AgentState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Idle => "idle",
            Self::AwaitingInput => "awaiting input",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Stopped => "stopped",
        }
    }
}

/// The request an Orchestrator chat is waiting on, so other viewers can answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPermission {
    pub request_id: String,
    pub tool: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub state: AgentState,
    pub pid: u32,
    pub model: String,
    pub auth_mode: ClaudeAuthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_permission: Option<PendingPermission>,
    pub started_at: f64,
    pub updated_at: f64,
}

impl AgentStatus {
    pub fn new(model: &str, auth_mode: ClaudeAuthMode, now: f64) -> Self {
        Self {
            state: AgentState::Starting,
            pid: crate::selfexec::current_pid(),
            model: model.to_string(),
            auth_mode,
            session_id: None,
            turns: 0,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            last_tool: None,
            last_text: None,
            error: None,
            pending_permission: None,
            started_at: now,
            updated_at: now,
        }
    }

    /// Usage measured by the SDK session, if any was reported.
    pub fn usage(&self) -> Option<crate::factory::broker::result::JobUsage> {
        (self.cost_usd.is_some() || self.input_tokens.is_some() || self.output_tokens.is_some())
            .then_some(crate::factory::broker::result::JobUsage {
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cost_usd: self.cost_usd,
            })
    }

    /// A live host rewrites its status at least every [`HEARTBEAT_SECS`]; a non-terminal
    /// status older than [`STALE_AFTER_SECS`] means the host died or hung.
    pub fn is_stale(&self, now: f64) -> bool {
        !self.state.is_terminal() && now - self.updated_at > STALE_AFTER_SECS
    }
}

pub fn status_path(job_dir: &Path) -> PathBuf {
    job_dir.join(STATUS_FILE)
}

pub fn write_status(job_dir: &Path, status: &AgentStatus) -> std::io::Result<()> {
    let path = status_path(job_dir);
    reject_if_symlink(&path).map_err(|e| std::io::Error::other(e.to_string()))?;
    let raw = serde_json::to_vec(status).map_err(std::io::Error::other)?;
    write_atomic(&path, &raw).map_err(|e| std::io::Error::other(e.to_string()))?;
    set_private_file_mode(&path).map_err(|e| std::io::Error::other(e.to_string()))
}

pub fn read_status(job_dir: &Path) -> Option<AgentStatus> {
    let path = status_path(job_dir);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STATUS_BYTES {
        return None;
    }
    serde_json::from_slice(&fs::read(&path).ok()?).ok()
}

pub fn clip(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let mut out: String = line.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
