//! Starts a run on the Antigravity SDK: the Python sidecar in `tandem/sidecar-antigravity`,
//! which speaks the same protocol as the Claude one.
//!
//! The user's Gemini API key goes to it in the first stdin line and nowhere else.

use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::foundry::store::private_dir;
use crate::foundry::store::repo::sha256_hex;

use super::policy::is_inside;
use super::sidecar::{MAX_TURNS_CAP, PROTOCOL_VERSION, SidecarCommand, output_schema, role_name};
use super::{AgentRunRequest, RunnerError};

/// What the sidecar reports as the source of its key.
pub const KEY_SOURCE: &str = "GEMINI_API_KEY";

pub struct SdkLaunch {
    key: String,
    state_dir: PathBuf,
}

impl fmt::Debug for SdkLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SdkLaunch")
            .field("state_dir", &self.state_dir)
            .finish_non_exhaustive()
    }
}

impl SdkLaunch {
    /// `state_root` holds one folder of saved sessions per workspace.
    pub fn new(key: &str, state_root: &Path, factory_dir: &Path) -> Self {
        let workspace = sha256_hex(factory_dir.display().to_string().as_bytes());
        Self {
            key: key.trim().to_string(),
            state_dir: state_root.join(&workspace[..16]),
        }
    }

    /// Creates the folder for saved sessions, which must be out of the agent's reach.
    pub fn prepare(&self, req: &AgentRunRequest) -> Result<(), RunnerError> {
        if is_inside(&self.state_dir, &req.cwd)
            || req
                .write_roots
                .iter()
                .any(|root| is_inside(&self.state_dir, root))
        {
            return Err(RunnerError::InvalidRequest(
                "saved sessions must be outside the folders the agent works in".into(),
            ));
        }
        private_dir(&self.state_dir)?;
        Ok(())
    }

    pub(super) fn key_for_redaction(&self) -> &str {
        &self.key
    }

    pub fn request_line(&self, req: &AgentRunRequest) -> Value {
        json!({
            "protocol": PROTOCOL_VERSION,
            "run_id": req.run_id,
            "role": role_name(req.role),
            "prompt": req.prompt,
            "cwd": req.cwd.display().to_string(),
            "model": req.model,
            "max_turns": req.max_turns.clamp(1, MAX_TURNS_CAP),
            "write_roots": req.write_roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "output_schema": output_schema(req.output),
            "resume": req.resume,
            "state_dir": self.state_dir.display().to_string(),
            "api_key": self.key,
        })
    }
}

/// The sidecar in a source checkout, once `uv sync` has installed its packages.
pub fn locate_sdk() -> Option<SidecarCommand> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sidecar-antigravity");
    let python = dir.join(".venv/bin/python");
    let script = dir.join("launch.py");
    (python.is_file() && script.is_file()).then(|| SidecarCommand {
        program: python,
        // Isolated, so nothing in the worktree it starts in can stand in for a module.
        args: vec!["-IB".to_string(), script.display().to_string()],
    })
}
