//! The only module that touches the `claude-agent-sdk` crate. Everything else talks to
//! [`AgentSession`], so the crate can be patched or replaced here alone.

use std::collections::VecDeque;
use std::time::Duration;

use claude_agent_sdk::types::{
    ClaudeAgentOptions, PermissionMode, SessionId, SettingSource as SdkSettingSource, SystemPrompt,
    ToolName,
};
use claude_agent_sdk::{ClaudeError, ClaudeSDKClient};
use tokio::runtime::{Builder, Runtime};

use super::session::{
    AgentEvent, AgentSession, PermissionPolicy, SdkError, SessionConfig, SettingSource,
    normalize_json,
};

const MAX_EVENTS_PER_MESSAGE: usize = 1024;

pub struct ClaudeSdkSession {
    runtime: Option<Runtime>,
    client: Option<ClaudeSDKClient>,
    pending: VecDeque<AgentEvent>,
    closed: bool,
}

impl Default for ClaudeSdkSession {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeSdkSession {
    pub fn new() -> Self {
        Self {
            runtime: None,
            client: None,
            pending: VecDeque::new(),
            closed: false,
        }
    }

    fn parts(&mut self) -> Result<(&Runtime, &mut ClaudeSDKClient), SdkError> {
        if self.closed {
            return Err(SdkError::Closed);
        }
        match (self.runtime.as_ref(), self.client.as_mut()) {
            (Some(rt), Some(client)) => Ok((rt, client)),
            _ => Err(SdkError::NotStarted),
        }
    }
}

fn options_from(config: &SessionConfig) -> ClaudeAgentOptions {
    let mut options = ClaudeAgentOptions::builder().build();
    options.cwd = Some(config.cwd.clone());
    options.model = Some(config.model.clone());
    options.allowed_tools = config
        .allowed_tools
        .iter()
        .map(|t| ToolName::new(t.as_str()))
        .collect();
    options.disallowed_tools = config
        .disallowed_tools
        .iter()
        .map(|t| ToolName::new(t.as_str()))
        .collect();
    options.permission_mode = Some(match config.permission {
        PermissionPolicy::Default => PermissionMode::Default,
        PermissionPolicy::AcceptEdits => PermissionMode::AcceptEdits,
        PermissionPolicy::Plan => PermissionMode::Plan,
    });
    options.resume = config.resume_session_id.as_deref().map(SessionId::new);
    options.max_turns = Some(config.max_turns);
    options.max_buffer_size = Some(config.max_buffer_bytes);
    options.system_prompt = config
        .append_system_prompt
        .as_ref()
        .map(|s| SystemPrompt::String(s.clone()));
    options.setting_sources = Some(
        config
            .setting_sources
            .iter()
            .map(|s| match s {
                SettingSource::Project => SdkSettingSource::Project,
                SettingSource::User => SdkSettingSource::User,
            })
            .collect(),
    );
    options.env = config
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    options
}

fn map_error(err: ClaudeError) -> SdkError {
    match err {
        ClaudeError::CliNotFound(_) => SdkError::CliNotFound,
        other => SdkError::Transport(other.to_string()),
    }
}

impl AgentSession for ClaudeSdkSession {
    fn start(&mut self, config: &SessionConfig, prompt: &str) -> Result<(), SdkError> {
        config.validate()?;
        if self.client.is_some() {
            return Err(SdkError::InvalidConfig(
                "session already started".to_string(),
            ));
        }
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| SdkError::Transport(e.to_string()))?;
        let options = options_from(config);
        let cli_path = config.cli_path.clone();
        let mut client = runtime
            .block_on(ClaudeSDKClient::new(options, cli_path))
            .map_err(map_error)?;
        runtime
            .block_on(client.send_message(prompt))
            .map_err(map_error)?;
        self.runtime = Some(runtime);
        self.client = Some(client);
        Ok(())
    }

    fn send(&mut self, text: &str) -> Result<(), SdkError> {
        let (rt, client) = self.parts()?;
        rt.block_on(client.send_message(text)).map_err(map_error)
    }

    fn next_event(&mut self, timeout: Duration) -> Result<Option<AgentEvent>, SdkError> {
        if let Some(ev) = self.pending.pop_front() {
            return Ok(Some(ev));
        }
        let (rt, client) = self.parts()?;
        let next =
            rt.block_on(async { tokio::time::timeout(timeout, client.next_message()).await });
        let raw = match next {
            Err(_) => return Ok(None),
            Ok(None) => {
                self.closed = true;
                return Err(SdkError::Closed);
            }
            Ok(Some(Ok(message))) => serde_json::to_value(&message).ok(),
            Ok(Some(Err(ClaudeError::MessageParse { data, .. }))) => data,
            Ok(Some(Err(other))) => return Ok(Some(AgentEvent::Error(other.to_string()))),
        };
        let events = raw.map(|v| normalize_json(&v)).unwrap_or_else(|| {
            vec![AgentEvent::Other {
                kind: "unknown".to_string(),
            }]
        });
        self.pending
            .extend(events.into_iter().take(MAX_EVENTS_PER_MESSAGE));
        Ok(Some(self.pending.pop_front().unwrap_or(
            AgentEvent::Other {
                kind: "empty".to_string(),
            },
        )))
    }

    fn interrupt(&mut self) -> Result<(), SdkError> {
        let (rt, client) = self.parts()?;
        rt.block_on(client.interrupt()).map_err(map_error)
    }

    fn close(&mut self) -> Result<(), SdkError> {
        self.closed = true;
        if let (Some(rt), Some(mut client)) = (self.runtime.as_ref(), self.client.take()) {
            rt.block_on(client.close()).map_err(map_error)?;
        }
        Ok(())
    }
}

impl Drop for ClaudeSdkSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
