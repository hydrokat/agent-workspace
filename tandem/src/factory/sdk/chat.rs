//! The Claude Orchestrator's session: long-lived and multi-turn, with no result file and
//! no time limit. It shares `status.json`, `transcript.jsonl`, and `control/` with the
//! worker host, under `ideas/<id>/orchestrator/`.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::conversations;
use crate::factory::events::{Event, append, redact_event, reject_if_symlink};
use crate::factory::ids::is_valid_idea_id;
use crate::factory::machine::{Command, EventData};
use crate::factory::model::{Actor, ActorKind};
use crate::factory::redact::{RedactContext, redact};
use crate::factory::store::{FactoryStore, create_private_dir, current_time};

use super::auth::{
    SecretLookup, api_key_source_matches, host_env_violations, resolve_credential, session_env,
};
use super::control::{self, ControlCommand};
use super::host::{TRANSCRIPT_CAP_BYTES, TRANSCRIPT_FILE, append_transcript};
use super::permission::{Decision, Intake, PermissionBroker, PermissionError, PermissionRequest};
use super::session::{
    AgentEvent, AgentSession, MAX_TURNS_LIMIT, PermissionPolicy, PermissionReply, SdkError,
    SessionConfig,
};
use super::status::{
    AgentState, AgentStatus, HEARTBEAT_SECS, MAX_STATUS_TEXT_CHARS, PendingPermission, clip,
    write_status,
};

pub const ORCHESTRATOR_DIR: &str = "orchestrator";
const LOCK_FILE: &str = "chat.lock";
const MAX_ENTRIES: usize = 2000;
const MAX_DETAIL_CHARS: usize = 16_000;
const HISTORY_BYTES: u64 = 256 * 1024;
const MAX_EVENTS_PER_TICK: usize = 200;

pub fn orchestrator_dir(store: &FactoryStore, idea_id: &str) -> PathBuf {
    store
        .root
        .join("ideas")
        .join(idea_id)
        .join(ORCHESTRATOR_DIR)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub ts: f64,
    pub kind: String,
    pub detail: String,
}

/// Auto mode approves edits in the workspace, but these hold the Orchestrator's own rules,
/// the scripts it runs, the Factory records that say what a user approved, and the
/// Foundry store and socket.
const GUARDED_DIRS: [&str; 4] = [".agents", ".claude", ".agent-workspace", ".factory"];

#[derive(Debug, Clone)]
pub struct ChatConfig {
    pub workspace: PathBuf,
    pub idea_id: String,
    pub model: String,
    pub resume: Option<String>,
    pub cli_path: Option<PathBuf>,
    pub coord_session: Option<String>,
    pub coord_dir: Option<PathBuf>,
    /// Why tandem will not start a session, e.g. an unconfirmed sign-in risk.
    pub refusal: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("{0}")]
    Invalid(String),
    #[error("the Orchestrator chat for this idea is already open")]
    AlreadyOpen,
    #[error("the session has ended; relaunch the Orchestrator")]
    Ended,
    #[error(transparent)]
    Permission(#[from] PermissionError),
    #[error(transparent)]
    Session(#[from] SdkError),
}

fn invalid(e: impl ToString) -> ChatError {
    ChatError::Invalid(e.to_string())
}

pub struct Chat {
    store: FactoryStore,
    idea_id: String,
    dir: PathBuf,
    session: Box<dyn AgentSession>,
    config: SessionConfig,
    status: AgentStatus,
    broker: PermissionBroker,
    told_no_auto: bool,
    entries: VecDeque<Entry>,
    next_seq: u64,
    redact: RedactContext,
    last_written: f64,
    interrupting: bool,
    coord: Option<(PathBuf, String)>,
    revision: u64,
    /// Held while the session lives, so only one chat per idea runs at a time.
    lock: Option<File>,
}

impl Chat {
    /// Opens the idea's session. Sign-in problems do not return an error: they leave the
    /// chat `Failed` with the reason in the transcript so the pane can show it.
    pub fn open(
        store: &FactoryStore,
        config: ChatConfig,
        session: Box<dyn AgentSession>,
        lookup: &dyn SecretLookup,
        host_env: &BTreeMap<String, String>,
    ) -> Result<Self, ChatError> {
        if !is_valid_idea_id(&config.idea_id) {
            return Err(invalid(format!("invalid idea id: {:?}", config.idea_id)));
        }
        if store.get_idea(&config.idea_id).map_err(invalid)?.is_none() {
            return Err(invalid(format!("no such idea: {}", config.idea_id)));
        }
        let workspace = config.workspace.canonicalize().map_err(invalid)?;
        let dir = orchestrator_dir(store, &config.idea_id);
        for part in [dir.parent(), Some(dir.as_path())].into_iter().flatten() {
            reject_if_symlink(part).map_err(invalid)?;
            create_private_dir(part).map_err(invalid)?;
        }
        let lock_path = dir.join(LOCK_FILE);
        reject_if_symlink(&lock_path).map_err(invalid)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(invalid)?;
        lock.try_lock().map_err(|_| ChatError::AlreadyOpen)?;
        control::clear(&dir);

        let settings = store.settings().unwrap_or_default();
        let mode = settings.claude_auth_mode;
        let mut session_cfg = SessionConfig::new(workspace.clone(), config.model.clone());
        session_cfg.cli_path = config.cli_path.clone();
        session_cfg.permission = PermissionPolicy::Auto;
        // Auto mode still asks when it gives up on an action, so keep a way to answer.
        session_cfg.permission_prompts = true;
        session_cfg.disallowed_tools = GUARDED_DIRS.map(|dir| format!("Edit(./{dir}/**)")).to_vec();
        session_cfg.max_turns = MAX_TURNS_LIMIT;
        session_cfg.resume_session_id = config.resume.clone();
        session_cfg.tandem_env = BTreeMap::from([
            ("TANDEM_ROLE".to_string(), "orchestrator".to_string()),
            ("TANDEM_IDEA_ID".to_string(), config.idea_id.clone()),
            ("TANDEM_FACTORY_IDEA".to_string(), config.idea_id.clone()),
        ]);
        if let Some(id) = &config.coord_session {
            session_cfg
                .tandem_env
                .insert("TANDEM_SESSION_ID".to_string(), id.clone());
        }
        session_cfg.validate().map_err(invalid)?;

        let entries = load_history(&dir);
        let now = current_time();
        let mut status = AgentStatus::new(&config.model, mode, now);
        status.session_id = config.resume.clone();
        let mut chat = Self {
            store: store.clone(),
            idea_id: config.idea_id,
            next_seq: entries.back().map_or(1, |e| e.seq + 1),
            entries,
            dir,
            session,
            config: session_cfg,
            status,
            broker: PermissionBroker::new(&workspace),
            told_no_auto: false,
            redact: RedactContext::from_env(),
            last_written: now,
            interrupting: false,
            revision: 0,
            coord: config.coord_dir.zip(config.coord_session),
            lock: Some(lock),
        };
        chat.save();

        if let Some(refusal) = config.refusal {
            chat.fail(refusal);
            return Ok(chat);
        }
        let leaked = host_env_violations(mode, host_env);
        if !leaked.is_empty() {
            chat.fail(format!(
                "subscription mode refuses to start while {} is set; unset it or switch Factory Settings to API key",
                leaked.join(", ")
            ));
            return Ok(chat);
        }
        let credential = match resolve_credential(&settings, lookup) {
            Ok(credential) => credential,
            Err(e) => {
                chat.fail(e.to_string());
                return Ok(chat);
            }
        };
        chat.config.env = session_env(mode, credential.as_ref().map(|(c, _)| c));
        drop(credential);
        let started = chat.session.start(&chat.config, "");
        chat.config.env.clear();
        match started {
            Ok(()) => chat.set_state(AgentState::Idle),
            Err(e) => chat.fail(e.to_string()),
        }
        Ok(chat)
    }

    pub fn status(&self) -> &AgentStatus {
        &self.status
    }

    pub fn idea_id(&self) -> &str {
        &self.idea_id
    }

    pub fn session_config(&self) -> &SessionConfig {
        &self.config
    }

    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    pub fn pending(&self) -> Option<&PermissionRequest> {
        self.broker.current()
    }

    /// Bumped whenever something a viewer draws has changed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn submit(&mut self, text: &str, actor: &Actor) -> Result<(), ChatError> {
        ControlCommand::Message {
            text: text.to_string(),
        }
        .validate()
        .map_err(invalid)?;
        self.deliver(text)?;
        self.audit_control(actor, "message", Some(text.chars().count()));
        Ok(())
    }

    fn deliver(&mut self, text: &str) -> Result<(), ChatError> {
        if self.status.state.is_terminal() {
            return Err(ChatError::Ended);
        }
        if let Err(e) = self.session.send(text) {
            self.fail(e.to_string());
            return Err(e.into());
        }
        self.interrupting = false;
        self.record("user", text);
        if self.broker.current().is_none() {
            self.set_state(AgentState::Running);
        }
        Ok(())
    }

    /// Stops the current turn. Returns `false` when there was nothing to stop.
    pub fn interrupt(&mut self, actor: &Actor) -> Result<bool, ChatError> {
        let interrupted = self.interrupt_turn()?;
        if interrupted {
            self.audit_control(actor, "interrupt", None);
        }
        Ok(interrupted)
    }

    fn interrupt_turn(&mut self) -> Result<bool, ChatError> {
        if !matches!(
            self.status.state,
            AgentState::Running | AgentState::AwaitingInput
        ) {
            return Ok(false);
        }
        self.deny_pending("The user interrupted the turn");
        self.session.interrupt()?;
        self.interrupting = true;
        self.record("system", "interrupt requested");
        self.set_state(AgentState::Interrupted);
        Ok(true)
    }

    pub fn decide(
        &mut self,
        request_id: &str,
        decision: Decision,
        actor: &Actor,
    ) -> Result<(), ChatError> {
        let (request, reply) = self.broker.decide(request_id, decision, actor)?;
        self.audit(
            actor,
            &EventData::OrchestratorPermissionDecided {
                request: request.request_id.clone(),
                tool: request.tool.clone(),
                input_digest: request.input_digest.clone(),
                decision: decision.label().to_string(),
                session_id: self.status.session_id.clone(),
            },
        );
        self.record(
            "permission_decided",
            &format!("{} {} by {}", decision.label(), request.tool, actor.id),
        );
        self.reply(&request.cli_request_id, reply);
        self.after_permission();
        Ok(())
    }

    pub fn stop(&mut self, actor: &Actor) {
        if self.status.state.is_terminal() {
            return;
        }
        self.audit_control(actor, "stop", None);
        self.end(AgentState::Stopped);
    }

    /// Handles queued control commands and whatever the session has sent. Waits at most
    /// `poll` for the first event.
    pub fn tick(&mut self, poll: Duration) {
        for command in control::drain(&self.dir) {
            self.handle(command);
        }
        if self.status.state.is_terminal() {
            std::thread::sleep(poll);
        }
        let mut wait = poll;
        for _ in 0..MAX_EVENTS_PER_TICK {
            if self.status.state.is_terminal() {
                break;
            }
            match self.session.next_event(wait) {
                Ok(Some(event)) => self.apply(event),
                Ok(None) => break,
                Err(SdkError::Closed) => self.fail("claude session ended".to_string()),
                Err(e) => self.fail(e.to_string()),
            }
            wait = Duration::ZERO;
        }
        if !self.status.state.is_terminal() && current_time() - self.last_written >= HEARTBEAT_SECS
        {
            self.save();
        }
    }

    fn handle(&mut self, command: ControlCommand) {
        let outcome = match command {
            ControlCommand::Message { text } => self.deliver(&text),
            ControlCommand::Interrupt => self.interrupt_turn().map(drop),
            ControlCommand::Stop => {
                self.record("system", "stop requested");
                self.end(AgentState::Stopped);
                Ok(())
            }
            ControlCommand::Permission {
                request_id,
                decision,
                actor,
            } => self.decide(
                &request_id,
                decision,
                &Actor {
                    kind: ActorKind::User,
                    id: actor,
                },
            ),
        };
        if let Err(e) = outcome {
            self.record("error", &e.to_string());
        }
    }

    fn apply(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Init {
                session_id,
                api_key_source,
                permission_mode,
                ..
            } => {
                let mode = self.status.auth_mode;
                if !api_key_source_matches(mode, api_key_source.as_deref()) {
                    self.fail(format!(
                        "auth mismatch: Factory is set to {} but the CLI reported apiKeySource {}",
                        mode.label(),
                        api_key_source.as_deref().unwrap_or("none")
                    ));
                    return;
                }
                if !self.told_no_auto
                    && permission_mode.is_some_and(|m| m != PermissionPolicy::Auto.as_str())
                {
                    self.told_no_auto = true;
                    self.record(
                        "notice",
                        "Auto mode is not available for this model or is turned off in Claude \
                         settings, so tools will ask you first.",
                    );
                }
                let resumed = self.config.resume_session_id.as_deref() == Some(&session_id);
                if self.status.session_id.as_deref() != Some(&session_id) || resumed {
                    let first = self.status.turns == 0
                        && !self
                            .entries
                            .iter()
                            .any(|e| e.kind == "init" && e.detail == session_id);
                    self.status.session_id = Some(session_id.clone());
                    if first {
                        self.record("init", &session_id);
                        self.audit_session("started");
                    }
                    self.bind_conversation(&session_id);
                    self.save();
                }
            }
            AgentEvent::AssistantText(text) => {
                self.record("assistant", &text);
                self.status.last_text = Some(self.clean(&clip(&text, MAX_STATUS_TEXT_CHARS)));
                self.mark_busy();
            }
            AgentEvent::ToolUse { name, summary } => {
                let label = format!("{name} {summary}");
                self.record("tool", &label);
                self.status.last_tool = Some(self.clean(&clip(&label, MAX_STATUS_TEXT_CHARS)));
                self.mark_busy();
            }
            AgentEvent::ToolResult { is_error } => {
                if is_error {
                    self.record("tool_error", "tool failed");
                }
            }
            AgentEvent::Result {
                subtype,
                is_error,
                num_turns,
                cost_usd,
                input_tokens,
                output_tokens,
                ..
            } => {
                self.status.turns = self.status.turns.saturating_add(num_turns);
                self.status.cost_usd = cost_usd.or(self.status.cost_usd);
                let add = |a: Option<u64>, b: Option<u64>| match (a, b) {
                    (None, None) => None,
                    (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
                };
                self.status.input_tokens = add(self.status.input_tokens, input_tokens);
                self.status.output_tokens = add(self.status.output_tokens, output_tokens);
                if std::mem::take(&mut self.interrupting) {
                    self.record("system", "interrupted");
                } else if is_error {
                    self.record("error", &subtype);
                }
                self.broker.take_all();
                self.status.state = AgentState::Idle;
                self.save();
            }
            AgentEvent::PermissionRequest {
                request_id,
                tool,
                input,
            } => match self.broker.intake(&request_id, &tool, input) {
                Intake::Allow { reply, reason } => {
                    self.record("permission_auto", &format!("allowed {tool} ({reason})"));
                    self.reply(&request_id, reply);
                }
                Intake::Deny(reply) => {
                    self.record("permission_auto", &format!("denied {tool}"));
                    self.reply(&request_id, reply);
                }
                Intake::Ask(request) => {
                    self.record(
                        "permission_requested",
                        &format!("{} {}", request.tool, request.input_summary),
                    );
                    self.audit(
                        &system_actor(),
                        &EventData::OrchestratorPermissionRequested {
                            request: request.request_id,
                            tool: request.tool,
                            input_digest: request.input_digest,
                            session_id: self.status.session_id.clone(),
                        },
                    );
                    self.after_permission();
                }
            },
            AgentEvent::PermissionCancelled { request_id } => {
                if self.broker.cancel(&request_id).is_some() {
                    self.record("system", "permission request withdrawn");
                    self.after_permission();
                }
            }
            AgentEvent::Error(e) => self.record("error", &e),
            AgentEvent::Other { .. } => {}
        }
    }

    /// Records the session id for this pane, which collision checks and restarts read, and
    /// on the idea, which resume reads.
    fn bind_conversation(&mut self, session_id: &str) {
        if let Some((dir, pane_session)) = &self.coord {
            let _ = conversations::record(dir, pane_session, session_id);
        }
        let Ok(Some(idea)) = self.store.get_idea(&self.idea_id) else {
            return;
        };
        let bound = idea.orchestrator.and_then(|o| o.conversation);
        if bound.as_deref() == Some(session_id) {
            return;
        }
        let command = Command::BindOrchestrator {
            cli: "claude".to_string(),
            model: self.config.model.clone(),
            conversation: Some(session_id.to_string()),
        };
        if let Err(e) = self.store.execute(&self.idea_id, command, &system_actor()) {
            self.record("error", &format!("could not save the session id: {e}"));
        }
    }

    fn mark_busy(&mut self) {
        if self.broker.current().is_none() && !self.interrupting {
            self.set_state(AgentState::Running);
        }
    }

    fn after_permission(&mut self) {
        self.status.state = if self.broker.current().is_some() {
            AgentState::AwaitingInput
        } else {
            AgentState::Running
        };
        self.save();
    }

    fn reply(&mut self, cli_request_id: &str, reply: PermissionReply) {
        if let Err(e) = self.session.respond_permission(cli_request_id, reply) {
            self.fail(e.to_string());
        }
    }

    fn deny_pending(&mut self, message: &str) {
        for request in self.broker.take_all() {
            let reply = PermissionReply::Deny {
                message: message.to_string(),
            };
            let _ = self
                .session
                .respond_permission(&request.cli_request_id, reply);
        }
    }

    fn fail(&mut self, error: String) {
        let error = self.clean(&error);
        self.record("error", &error);
        self.status.error = Some(clip(&error, MAX_STATUS_TEXT_CHARS));
        self.end(AgentState::Failed);
    }

    fn end(&mut self, state: AgentState) {
        self.broker.take_all();
        let _ = self.session.close();
        control::clear(&self.dir);
        self.status.state = state;
        self.save();
        self.audit_session("finished");
        self.lock = None;
    }

    fn set_state(&mut self, state: AgentState) {
        if self.status.state != state {
            self.status.state = state;
            self.save();
        }
    }

    fn save(&mut self) {
        self.status.pending_permission = self.broker.current().map(|p| PendingPermission {
            request_id: p.request_id.clone(),
            tool: p.tool.clone(),
            summary: self.clean(&p.input_summary),
        });
        self.status.updated_at = current_time();
        self.last_written = self.status.updated_at;
        self.revision += 1;
        let _ = write_status(&self.dir, &self.status);
    }

    fn clean(&self, text: &str) -> String {
        crate::sanitize::clean(redact(text, &self.redact).as_str())
    }

    fn record(&mut self, kind: &str, detail: &str) {
        let mut detail = self.clean(detail);
        if let Some((cut, _)) = detail.char_indices().nth(MAX_DETAIL_CHARS) {
            detail.truncate(cut);
            detail.push('…');
        }
        let entry = Entry {
            seq: self.next_seq,
            ts: current_time(),
            kind: kind.to_string(),
            detail,
        };
        self.next_seq += 1;
        self.revision += 1;
        if let Ok(line) = serde_json::to_string(&entry) {
            let _ = append_transcript(&self.dir.join(TRANSCRIPT_FILE), &line, TRANSCRIPT_CAP_BYTES);
        }
        self.entries.push_back(entry);
        while self.entries.len() > MAX_ENTRIES {
            self.entries.pop_front();
        }
    }

    fn audit(&self, actor: &Actor, data: &EventData) {
        let Ok(event) = Event::from_data(
            current_time(),
            actor.clone(),
            self.idea_id.clone(),
            None,
            data,
        ) else {
            return;
        };
        let _ = append(
            &self.store.events_path(),
            &self.store.lock_path(),
            &[redact_event(event, &self.redact)],
        );
    }

    fn audit_control(&self, actor: &Actor, action: &str, chars: Option<usize>) {
        self.audit(
            actor,
            &EventData::OrchestratorControl {
                action: action.to_string(),
                chars,
            },
        );
    }

    fn audit_session(&self, phase: &str) {
        self.audit(
            &system_actor(),
            &EventData::OrchestratorSession {
                phase: phase.to_string(),
                state: self.status.state.label().to_string(),
                auth_mode: self.status.auth_mode.as_str().to_string(),
                session_id: self.status.session_id.clone(),
            },
        );
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        if !self.status.state.is_terminal() {
            self.end(AgentState::Stopped);
        }
    }
}

fn system_actor() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "orchestrator-chat".to_string(),
    }
}

pub(crate) fn load_history(dir: &Path) -> VecDeque<Entry> {
    let path = dir.join(TRANSCRIPT_FILE);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return VecDeque::new();
    };
    if !meta.is_file() {
        return VecDeque::new();
    }
    let mut raw = Vec::new();
    let read = File::open(&path).and_then(|mut file| {
        file.seek(SeekFrom::Start(meta.len().saturating_sub(HISTORY_BYTES)))?;
        file.read_to_end(&mut raw)
    });
    if read.is_err() {
        return VecDeque::new();
    }
    let mut entries: VecDeque<Entry> = String::from_utf8_lossy(&raw)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    while entries.len() > MAX_ENTRIES {
        entries.pop_front();
    }
    entries
}
