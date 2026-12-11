use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::session::{AgentEvent, AgentSession, PermissionReply, SdkError, SessionConfig};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FakeLog {
    pub prompts: Vec<String>,
    pub interrupts: u32,
    pub closed: bool,
    pub started_with: Option<String>,
    pub replies: Vec<(String, PermissionReply)>,
}

/// Scripted session for tests: replays steps in order (`None` is an idle poll), then
/// reports `Closed`, or idles forever when held open.
pub struct FakeSession {
    script: VecDeque<Option<AgentEvent>>,
    log: Arc<Mutex<FakeLog>>,
    started: bool,
    closed: bool,
    hold_open: bool,
}

impl FakeSession {
    pub fn new(script: Vec<AgentEvent>) -> Self {
        Self::with_steps(script.into_iter().map(Some).collect())
    }

    pub fn with_steps(steps: Vec<Option<AgentEvent>>) -> Self {
        Self {
            script: steps.into(),
            log: Arc::new(Mutex::new(FakeLog::default())),
            started: false,
            closed: false,
            hold_open: false,
        }
    }

    pub fn hold_open(mut self) -> Self {
        self.hold_open = true;
        self
    }

    pub fn shared_log(&self) -> Arc<Mutex<FakeLog>> {
        self.log.clone()
    }

    pub fn log(&self) -> FakeLog {
        self.log.lock().map(|l| l.clone()).unwrap_or_default()
    }

    fn with_log(&self, f: impl FnOnce(&mut FakeLog)) {
        if let Ok(mut log) = self.log.lock() {
            f(&mut log);
        }
    }
}

impl AgentSession for FakeSession {
    fn start(&mut self, config: &SessionConfig, prompt: &str) -> Result<(), SdkError> {
        config.validate()?;
        self.started = true;
        self.closed = false;
        let model = config.model.clone();
        self.with_log(|l| {
            l.started_with = Some(model);
            if !prompt.is_empty() {
                l.prompts.push(prompt.to_string());
            }
        });
        Ok(())
    }

    fn send(&mut self, text: &str) -> Result<(), SdkError> {
        if !self.started {
            return Err(SdkError::NotStarted);
        }
        self.with_log(|l| l.prompts.push(text.to_string()));
        Ok(())
    }

    fn next_event(&mut self, timeout: Duration) -> Result<Option<AgentEvent>, SdkError> {
        if !self.started {
            return Err(SdkError::NotStarted);
        }
        if self.closed {
            return Err(SdkError::Closed);
        }
        match self.script.pop_front() {
            Some(Some(ev)) => Ok(Some(ev)),
            Some(None) => {
                std::thread::sleep(timeout.min(Duration::from_millis(20)));
                Ok(None)
            }
            None if self.hold_open => {
                std::thread::sleep(timeout.min(Duration::from_millis(20)));
                Ok(None)
            }
            None => Err(SdkError::Closed),
        }
    }

    fn interrupt(&mut self) -> Result<(), SdkError> {
        self.with_log(|l| l.interrupts += 1);
        Ok(())
    }

    fn respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
    ) -> Result<(), SdkError> {
        let id = request_id.to_string();
        self.with_log(|l| l.replies.push((id, reply)));
        Ok(())
    }

    fn close(&mut self) -> Result<(), SdkError> {
        self.closed = true;
        self.with_log(|l| l.closed = true);
        Ok(())
    }
}
