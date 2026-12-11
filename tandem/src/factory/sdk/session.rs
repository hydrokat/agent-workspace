use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::adapters::base::validate_model_for_cli;

pub const DEFAULT_MAX_TURNS: u32 = 200;
pub const MAX_TURNS_LIMIT: u32 = 1000;
pub const DEFAULT_MAX_BUFFER_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_BUFFER_LIMIT: usize = 64 * 1024 * 1024;
const TOOL_SUMMARY_MAX_CHARS: usize = 120;

#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    #[error("invalid session config: {0}")]
    InvalidConfig(String),
    #[error("session not started")]
    NotStarted,
    #[error("session closed")]
    Closed,
    #[error("claude CLI not found")]
    CliNotFound,
    #[error("sdk transport error: {0}")]
    Transport(String),
}

/// Denies the file-editing tools anywhere inside the session's working directory.
pub const NO_WORKTREE_EDITS: &str = "Edit(./**)";

/// Closed set of permission modes a tandem session may use. `bypassPermissions` is
/// deliberately absent so no config or file can ask for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PermissionPolicy {
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    /// Claude's classifier approves or blocks each action, so nobody has to answer prompts.
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "plan")]
    Plan,
}

impl PermissionPolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "default" => Some(Self::Default),
            "acceptEdits" => Some(Self::AcceptEdits),
            "auto" => Some(Self::Auto),
            "plan" => Some(Self::Plan),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Auto => "auto",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingSource {
    Project,
    User,
}

#[derive(Clone)]
pub struct SessionConfig {
    pub cli_path: Option<PathBuf>,
    pub cwd: PathBuf,
    pub model: String,
    pub append_system_prompt: Option<String>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub permission: PermissionPolicy,
    pub resume_session_id: Option<String>,
    pub max_turns: u32,
    pub max_buffer_bytes: usize,
    pub setting_sources: Vec<SettingSource>,
    pub env: BTreeMap<String, String>,
    /// Ask the caller about tool use (`AgentEvent::PermissionRequest`) instead of letting
    /// the CLI deny anything that would need a prompt.
    pub permission_prompts: bool,
    /// `TANDEM_*` markers set by tandem itself. Never filled from a file.
    pub tandem_env: BTreeMap<String, String>,
}

impl SessionConfig {
    pub fn new(cwd: PathBuf, model: impl Into<String>) -> Self {
        Self {
            cli_path: None,
            cwd,
            model: model.into(),
            append_system_prompt: None,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            permission: PermissionPolicy::Default,
            resume_session_id: None,
            max_turns: DEFAULT_MAX_TURNS,
            max_buffer_bytes: DEFAULT_MAX_BUFFER_BYTES,
            setting_sources: vec![SettingSource::Project, SettingSource::User],
            env: BTreeMap::new(),
            permission_prompts: false,
            tandem_env: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), SdkError> {
        let invalid = |m: String| Err(SdkError::InvalidConfig(m));
        if self.max_turns == 0 || self.max_turns > MAX_TURNS_LIMIT {
            return invalid(format!("max_turns must be 1..={MAX_TURNS_LIMIT}"));
        }
        if self.max_buffer_bytes == 0 || self.max_buffer_bytes > MAX_BUFFER_LIMIT {
            return invalid(format!("max_buffer_bytes must be 1..={MAX_BUFFER_LIMIT}"));
        }
        if let Err(e) = validate_model_for_cli("claude", &self.model) {
            return invalid(format!("model: {e}"));
        }
        if let Some(id) = &self.resume_session_id
            && !is_session_id(id)
        {
            return invalid("resume session id must be a UUID".to_string());
        }
        if !self.cwd.is_absolute() || !self.cwd.is_dir() {
            return invalid(format!(
                "cwd {} is not an existing absolute directory",
                self.cwd.display()
            ));
        }
        for tool in self.allowed_tools.iter().chain(&self.disallowed_tools) {
            if !is_tool_pattern(tool) {
                return invalid(format!("tool pattern {tool:?} is not allowed"));
            }
        }
        for key in self.env.keys() {
            if !is_env_name(key) {
                return invalid(format!("env name {key:?} is invalid"));
            }
        }
        for key in self.tandem_env.keys() {
            if !is_tandem_env_name(key) {
                return invalid(format!("env name {key:?} is invalid"));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: BTreeMap<&str, &str> = self.env.keys().map(|k| (k.as_str(), "***")).collect();
        f.debug_struct("SessionConfig")
            .field("cli_path", &self.cli_path)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("allowed_tools", &self.allowed_tools)
            .field("disallowed_tools", &self.disallowed_tools)
            .field("permission", &self.permission)
            .field("resume_session_id", &self.resume_session_id)
            .field("max_turns", &self.max_turns)
            .field("max_buffer_bytes", &self.max_buffer_bytes)
            .field("setting_sources", &self.setting_sources)
            .field("env", &env)
            .field("permission_prompts", &self.permission_prompts)
            .field("tandem_env", &self.tandem_env)
            .finish()
    }
}

pub fn is_session_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    parts.len() == 5
        && parts
            .iter()
            .zip(lens)
            .all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

const RESERVED_ENV_NAMES: [&str; 12] = [
    "PATH",
    "HOME",
    "SHELL",
    "USER",
    "TMPDIR",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONPATH",
    "PERL5LIB",
    "RUBYLIB",
    "CLAUDE_CONFIG_DIR",
    "BASH_ENV",
];
const RESERVED_ENV_PREFIXES: [&str; 4] = ["LD_", "DYLD_", "TANDEM_", "CLAUDE_CODE_"];

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 64
        && !RESERVED_ENV_NAMES.contains(&name)
        && !RESERVED_ENV_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn is_tandem_env_name(name: &str) -> bool {
    name.strip_prefix("TANDEM_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    })
}

fn is_tool_pattern(tool: &str) -> bool {
    !tool.is_empty()
        && tool.len() <= 200
        && !tool.starts_with('-')
        && !tool.contains(',')
        && tool.chars().all(|c| !c.is_control())
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Init {
        session_id: String,
        model: Option<String>,
        api_key_source: Option<String>,
        /// The mode the CLI actually started in, which can differ from the one asked for.
        permission_mode: Option<String>,
    },
    AssistantText(String),
    ToolUse {
        name: String,
        summary: String,
    },
    ToolResult {
        is_error: bool,
    },
    Result {
        session_id: String,
        subtype: String,
        is_error: bool,
        num_turns: u32,
        cost_usd: Option<f64>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
    },
    PermissionRequest {
        request_id: String,
        tool: String,
        input: Value,
    },
    PermissionCancelled {
        request_id: String,
    },
    Other {
        kind: String,
    },
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PermissionReply {
    Allow { input: Value },
    Deny { message: String },
}

/// One tandem-owned SDK session. Implementations hide any async runtime; callers poll
/// `next_event` with a timeout so they can interleave control work.
pub trait AgentSession {
    fn start(&mut self, config: &SessionConfig, prompt: &str) -> Result<(), SdkError>;
    fn send(&mut self, text: &str) -> Result<(), SdkError>;
    /// `Ok(None)` on timeout, `Err(SdkError::Closed)` once the stream has ended.
    fn next_event(&mut self, timeout: Duration) -> Result<Option<AgentEvent>, SdkError>;
    fn interrupt(&mut self) -> Result<(), SdkError>;
    fn respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
    ) -> Result<(), SdkError>;
    fn close(&mut self) -> Result<(), SdkError>;
}

/// Maps one raw stream message (as emitted by the CLI) to tandem events. Unknown shapes
/// become `Other` so newer CLI message types never break a session.
pub fn normalize_json(value: &Value) -> Vec<AgentEvent> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return vec![AgentEvent::Other {
            kind: "unknown".to_string(),
        }];
    };
    let str_field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    match kind {
        "system" if value.get("subtype").and_then(Value::as_str) == Some("init") => {
            match str_field(value, "session_id") {
                Some(session_id) => vec![AgentEvent::Init {
                    session_id,
                    model: str_field(value, "model"),
                    api_key_source: str_field(value, "apiKeySource"),
                    permission_mode: str_field(value, "permissionMode"),
                }],
                None => vec![AgentEvent::Other {
                    kind: "system".to_string(),
                }],
            }
        }
        "assistant" => {
            let blocks = value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut out = Vec::new();
            for block in &blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = str_field(block, "text")
                            && !text.is_empty()
                        {
                            out.push(AgentEvent::AssistantText(text));
                        }
                    }
                    Some("tool_use") => out.push(AgentEvent::ToolUse {
                        name: str_field(block, "name").unwrap_or_else(|| "tool".to_string()),
                        summary: tool_summary(block.get("input")),
                    }),
                    _ => {}
                }
            }
            out
        }
        "user" => value
            .pointer("/message/content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                    .map(|b| AgentEvent::ToolResult {
                        is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        "result" => {
            let usage = value.get("usage");
            let tokens = |k: &str| usage.and_then(|u| u.get(k)).and_then(Value::as_u64);
            let input_tokens = match (
                tokens("input_tokens"),
                tokens("cache_read_input_tokens"),
                tokens("cache_creation_input_tokens"),
            ) {
                (None, None, None) => None,
                (a, b, c) => Some(a.unwrap_or(0) + b.unwrap_or(0) + c.unwrap_or(0)),
            };
            vec![AgentEvent::Result {
                session_id: str_field(value, "session_id").unwrap_or_default(),
                subtype: str_field(value, "subtype").unwrap_or_default(),
                is_error: value
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                num_turns: value
                    .get("num_turns")
                    .and_then(Value::as_u64)
                    .map(|n| n.min(u64::from(u32::MAX)) as u32)
                    .unwrap_or(0),
                cost_usd: value
                    .get("total_cost_usd")
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0),
                input_tokens,
                output_tokens: tokens("output_tokens"),
            }]
        }
        "control_request"
            if value.pointer("/request/subtype").and_then(Value::as_str)
                == Some("can_use_tool") =>
        {
            match (
                str_field(value, "request_id"),
                value.get("request").and_then(|r| str_field(r, "tool_name")),
            ) {
                (Some(request_id), Some(tool)) => vec![AgentEvent::PermissionRequest {
                    request_id,
                    tool,
                    input: value
                        .pointer("/request/input")
                        .cloned()
                        .unwrap_or(Value::Null),
                }],
                _ => vec![AgentEvent::Other {
                    kind: "control_request".to_string(),
                }],
            }
        }
        "control_cancel_request" => match str_field(value, "request_id") {
            Some(request_id) => vec![AgentEvent::PermissionCancelled { request_id }],
            None => vec![AgentEvent::Other {
                kind: "control_cancel_request".to_string(),
            }],
        },
        other => vec![AgentEvent::Other {
            kind: other.chars().take(64).collect(),
        }],
    }
}

fn tool_summary(input: Option<&Value>) -> String {
    let Some(input) = input else {
        return String::new();
    };
    let raw = [
        "file_path",
        "path",
        "pattern",
        "command",
        "url",
        "description",
    ]
    .iter()
    .find_map(|k| input.get(*k).and_then(Value::as_str))
    .unwrap_or_default();
    let line = raw.lines().next().unwrap_or_default();
    let mut summary: String = line.chars().take(TOOL_SUMMARY_MAX_CHARS).collect();
    if line.chars().count() > TOOL_SUMMARY_MAX_CHARS {
        summary.pop();
        summary.push('…');
    }
    summary
}
