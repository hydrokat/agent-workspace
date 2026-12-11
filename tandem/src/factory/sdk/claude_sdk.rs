//! Drives the official `claude` CLI over its stream-json protocol. This is the only module
//! that starts it non-interactively; everything else talks to [`AgentSession`].

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::session::{
    AgentEvent, AgentSession, PermissionReply, SdkError, SessionConfig, SettingSource,
    normalize_json,
};

const MAX_EVENTS_PER_MESSAGE: usize = 1024;
const QUEUED_LINES: usize = 1024;
const STDERR_TAIL_BYTES: usize = 4 * 1024;
/// Shorter than the time `team::terminate_agent` waits before it kills the pane.
const CLOSE_GRACE: Duration = Duration::from_millis(1500);
/// Time for output already written by a CLI that has exited to be read.
const EXIT_DRAIN: Duration = Duration::from_millis(500);

enum Line {
    Text(Vec<u8>),
    TooLong,
}

pub struct ClaudeSdkSession {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: Option<Receiver<Line>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_reader: Option<JoinHandle<()>>,
    pending: VecDeque<AgentEvent>,
    turn_active: bool,
    exited_at: Option<Instant>,
    ended: bool,
    interrupts: u64,
}

impl Default for ClaudeSdkSession {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeSdkSession {
    pub fn new() -> Self {
        Self {
            child: None,
            stdin: None,
            lines: None,
            stderr: Arc::new(Mutex::new(Vec::new())),
            stderr_reader: None,
            pending: VecDeque::new(),
            turn_active: false,
            exited_at: None,
            ended: false,
            interrupts: 0,
        }
    }

    fn write(&mut self, message: &Value) -> Result<(), SdkError> {
        if self.lines.is_none() {
            return Err(SdkError::NotStarted);
        }
        let stdin = self.stdin.as_mut().ok_or(SdkError::Closed)?;
        let mut line = message.to_string();
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|e| SdkError::Transport(e.to_string()))
    }

    /// A child of the CLI can keep its output open after the CLI has died, so an exit has
    /// to be looked for rather than inferred from the end of output.
    fn exit_has_drained(&mut self) -> bool {
        let exited = self
            .child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
        exited && self.exited_at.get_or_insert_with(Instant::now).elapsed() >= EXIT_DRAIN
    }

    /// Ends the stream, reporting a failed exit first.
    fn end(&mut self) -> Result<Option<AgentEvent>, SdkError> {
        self.ended = true;
        match self.exit_error() {
            Some(error) => Ok(Some(AgentEvent::Error(error))),
            None => Err(SdkError::Closed),
        }
    }

    fn exit_error(&mut self) -> Option<String> {
        let status = wait_for(self.child.as_mut()?, CLOSE_GRACE)?;
        self.child = None;
        if status.success() {
            return None;
        }
        // A grandchild can keep stderr open, so the wait for its reader is bounded.
        if let Some(reader) = self.stderr_reader.take() {
            let deadline = Instant::now() + CLOSE_GRACE;
            while !reader.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let tail = self
            .stderr
            .lock()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default();
        Some(format!("claude exited with {status}: {tail}"))
    }
}

fn wait_for(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => return None,
        }
    }
}

/// Relative entries are skipped: a worker starts inside a repository, which must not be able
/// to supply the `claude` that runs.
pub fn find_cli(path: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    let on_path = path
        .map(|p| std::env::split_paths(p).collect::<Vec<_>>())
        .unwrap_or_default();
    let in_home = home.into_iter().flat_map(|h| {
        [
            ".npm-global/bin",
            ".local/bin",
            "node_modules/.bin",
            ".yarn/bin",
            ".claude/local",
        ]
        .map(|dir| h.join(dir))
    });
    on_path
        .into_iter()
        .chain(in_home)
        .chain([PathBuf::from("/usr/local/bin")])
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("claude"))
        .find(|p| is_runnable(p))
}

fn is_runnable(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        m.is_file()
    })
}

fn command_for(cli: PathBuf, config: &SessionConfig) -> Command {
    let sources: Vec<&str> = config
        .setting_sources
        .iter()
        .map(|s| match s {
            SettingSource::Project => "project",
            SettingSource::User => "user",
        })
        .collect();
    let mut cmd = Command::new(cli);
    cmd.args(["--print", "--verbose"])
        .args(["--output-format", "stream-json"])
        .args(["--input-format", "stream-json"])
        .args(["--model", &config.model])
        .args(["--max-turns", &config.max_turns.to_string()])
        .args(["--permission-mode", config.permission.as_str()])
        .args(["--setting-sources", &sources.join(",")]);
    if !config.allowed_tools.is_empty() {
        cmd.args(["--allowedTools", &config.allowed_tools.join(",")]);
    }
    if !config.disallowed_tools.is_empty() {
        cmd.args(["--disallowedTools", &config.disallowed_tools.join(",")]);
    }
    if config.permission_prompts {
        cmd.args(["--permission-prompt-tool", "stdio"]);
    }
    if let Some(id) = &config.resume_session_id {
        cmd.args(["--resume", id]);
    }
    if let Some(prompt) = &config.append_system_prompt {
        cmd.args(["--append-system-prompt", prompt]);
    }
    cmd.current_dir(&config.cwd)
        .env("PWD", &config.cwd)
        .envs(&config.env)
        .envs(&config.tandem_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Forwards complete lines of at most `cap` bytes. It never times out: a CLI that is
/// thinking or running a long tool is silent for minutes.
fn read_lines(out: impl Read, cap: usize, tx: SyncSender<Line>) {
    let mut reader = BufReader::new(out);
    let mut line = Vec::new();
    let mut overflow = false;
    loop {
        let (used, complete) = {
            let Ok(chunk) = reader.fill_buf() else { break };
            if chunk.is_empty() {
                break;
            }
            let newline = chunk.iter().position(|b| *b == b'\n');
            let end = newline.unwrap_or(chunk.len());
            if !overflow && line.len() + end <= cap {
                line.extend_from_slice(&chunk[..end]);
            } else {
                overflow = true;
                line.clear();
            }
            (newline.map_or(end, |n| n + 1), newline.is_some())
        };
        reader.consume(used);
        if complete {
            let message = if std::mem::take(&mut overflow) {
                Line::TooLong
            } else {
                Line::Text(std::mem::take(&mut line))
            };
            if tx.send(message).is_err() {
                return;
            }
        }
    }
    if !line.is_empty() {
        let _ = tx.send(Line::Text(line));
    }
}

fn keep_tail(mut err: impl Read, tail: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 1024];
    while let Ok(n @ 1..) = err.read(&mut chunk) {
        if let Ok(mut buf) = tail.lock() {
            buf.extend_from_slice(&chunk[..n]);
            let excess = buf.len().saturating_sub(STDERR_TAIL_BYTES);
            buf.drain(..excess);
        }
    }
}

impl AgentSession for ClaudeSdkSession {
    fn start(&mut self, config: &SessionConfig, prompt: &str) -> Result<(), SdkError> {
        config.validate()?;
        if self.lines.is_some() {
            return Err(SdkError::InvalidConfig(
                "session already started".to_string(),
            ));
        }
        let cli = config
            .cli_path
            .clone()
            .or_else(|| {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                find_cli(std::env::var_os("PATH").as_deref(), home.as_deref())
            })
            .ok_or(SdkError::CliNotFound)?;
        let mut child = command_for(cli, config).spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SdkError::CliNotFound
            } else {
                SdkError::Transport(e.to_string())
            }
        })?;
        let (tx, rx) = sync_channel(QUEUED_LINES);
        let cap = config.max_buffer_bytes;
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || read_lines(out, cap, tx));
        }
        if let Some(err) = child.stderr.take() {
            let tail = self.stderr.clone();
            self.stderr_reader = Some(std::thread::spawn(move || keep_tail(err, tail)));
        }
        self.stdin = child.stdin.take();
        self.lines = Some(rx);
        self.child = Some(child);
        if prompt.is_empty() {
            return Ok(());
        }
        self.send(prompt)
    }

    fn send(&mut self, text: &str) -> Result<(), SdkError> {
        self.write(&json!({"type": "user", "message": {"role": "user", "content": text}}))?;
        self.turn_active = true;
        Ok(())
    }

    fn next_event(&mut self, timeout: Duration) -> Result<Option<AgentEvent>, SdkError> {
        if let Some(ev) = self.pending.pop_front() {
            return Ok(Some(ev));
        }
        if self.ended {
            return Err(SdkError::Closed);
        }
        let lines = self.lines.as_ref().ok_or(SdkError::NotStarted)?;
        let raw = match lines.recv_timeout(timeout) {
            Ok(Line::Text(raw)) => raw,
            Ok(Line::TooLong) => {
                return Ok(Some(AgentEvent::Error(
                    "claude sent a message over the size limit; skipped".to_string(),
                )));
            }
            Err(RecvTimeoutError::Timeout) if self.exit_has_drained() => return self.end(),
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => return self.end(),
        };
        let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
            return Ok(Some(AgentEvent::Other {
                kind: "unparsable".to_string(),
            }));
        };
        let events = normalize_json(&value);
        if value["type"] == "control_request"
            && !matches!(events.first(), Some(AgentEvent::PermissionRequest { .. }))
        {
            self.write(&json!({"type": "control_response", "response": {
                "subtype": "error",
                "request_id": value["request_id"],
                "error": "not supported by tandem",
            }}))?;
        }
        if value["type"] == "result" {
            self.turn_active = false;
        }
        self.pending
            .extend(events.into_iter().take(MAX_EVENTS_PER_MESSAGE));
        Ok(Some(self.pending.pop_front().unwrap_or(
            AgentEvent::Other {
                kind: "empty".to_string(),
            },
        )))
    }

    fn interrupt(&mut self) -> Result<(), SdkError> {
        self.interrupts += 1;
        self.write(&json!({
            "type": "control_request",
            "request_id": format!("tandem-interrupt-{}", self.interrupts),
            "request": {"subtype": "interrupt"},
        }))
    }

    fn respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
    ) -> Result<(), SdkError> {
        let response = match reply {
            PermissionReply::Allow { input } => json!({"behavior": "allow", "updatedInput": input}),
            PermissionReply::Deny { message } => json!({"behavior": "deny", "message": message}),
        };
        self.write(&json!({"type": "control_response", "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        }}))
    }

    fn close(&mut self) -> Result<(), SdkError> {
        if self.turn_active {
            let _ = self.interrupt();
            self.turn_active = false;
        }
        self.stdin = None;
        if let Some(mut child) = self.child.take()
            && wait_for(&mut child, CLOSE_GRACE).is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(())
    }
}

impl Drop for ClaudeSdkSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
