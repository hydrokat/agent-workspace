use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

use crate::factory::events::reject_if_symlink;
use crate::factory::store::write_atomic;

use super::permission::{Decision, is_user_actor_id};
use super::session::is_session_id;

pub const CONTROL_DIR: &str = "control";
pub const MAX_MESSAGE_CHARS: usize = 16 * 1024;
pub const MAX_QUEUED: usize = 32;
const MAX_FILE_BYTES: u64 = 80 * 1024;

static SEQ: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlCommand {
    Message {
        text: String,
    },
    Interrupt,
    Stop,
    /// A user's answer to one pending permission request.
    Permission {
        request_id: String,
        decision: Decision,
        actor: String,
    },
}

impl ControlCommand {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Message { .. } => "message",
            Self::Interrupt => "interrupt",
            Self::Stop => "stop",
            Self::Permission { .. } => "permission",
        }
    }

    pub(crate) fn validate(&self) -> Result<(), ControlError> {
        if let Self::Permission {
            request_id, actor, ..
        } = self
        {
            if !is_session_id(request_id) {
                return Err(ControlError::Invalid("bad request id".to_string()));
            }
            if !is_user_actor_id(actor) {
                return Err(ControlError::Invalid(
                    "only a user may decide a permission request".to_string(),
                ));
            }
        }
        if let Self::Message { text } = self {
            if text.trim().is_empty() {
                return Err(ControlError::Invalid("message is empty".to_string()));
            }
            if text.chars().count() > MAX_MESSAGE_CHARS {
                return Err(ControlError::Invalid(format!(
                    "message is longer than {MAX_MESSAGE_CHARS} characters"
                )));
            }
            if text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            {
                return Err(ControlError::Invalid(
                    "message contains control characters".to_string(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("invalid control command: {0}")]
    Invalid(String),
    #[error("control inbox is full ({MAX_QUEUED} pending)")]
    Full,
    #[error("control inbox unavailable: {0}")]
    Io(String),
}

pub fn control_dir(job_dir: &Path) -> PathBuf {
    job_dir.join(CONTROL_DIR)
}

fn io_err(e: impl ToString) -> ControlError {
    ControlError::Io(e.to_string())
}

fn ensure_dir(dir: &Path) -> Result<(), ControlError> {
    reject_if_symlink(dir).map_err(io_err)?;
    fs::create_dir_all(dir).map_err(io_err)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io_err)?;
    }
    Ok(())
}

fn pending_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
}

/// Drops everything queued, so a command meant for one session never reaches the next.
pub fn clear(job_dir: &Path) {
    let dir = control_dir(job_dir);
    if reject_if_symlink(&dir).is_err() {
        return;
    }
    for path in pending_files(&dir) {
        let _ = fs::remove_file(path);
    }
}

pub fn enqueue(job_dir: &Path, command: &ControlCommand) -> Result<PathBuf, ControlError> {
    command.validate()?;
    let dir = control_dir(job_dir);
    ensure_dir(&dir)?;
    if pending_files(&dir).len() >= MAX_QUEUED {
        return Err(ControlError::Full);
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!(
        "{nanos:020}-{:05}-{seq:04}-{}.json",
        crate::selfexec::current_pid() % 100_000,
        command.label()
    ));
    let raw = serde_json::to_vec(command).map_err(io_err)?;
    write_atomic(&path, &raw).map_err(io_err)?;
    Ok(path)
}

/// Removes and returns queued commands in arrival order. Files that are symlinks, oversized,
/// unparsable, or invalid are deleted and skipped.
pub fn drain(job_dir: &Path) -> Vec<ControlCommand> {
    let dir = control_dir(job_dir);
    if reject_if_symlink(&dir).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for path in pending_files(&dir).into_iter().take(MAX_QUEUED) {
        let parsed = fs::symlink_metadata(&path)
            .ok()
            .filter(|m| m.is_file() && !m.file_type().is_symlink() && m.len() <= MAX_FILE_BYTES)
            .and_then(|_| fs::read(&path).ok())
            .and_then(|raw| serde_json::from_slice::<ControlCommand>(&raw).ok())
            .filter(|c| c.validate().is_ok());
        let _ = fs::remove_file(&path);
        if let Some(cmd) = parsed {
            out.push(cmd);
        }
    }
    out
}
