//! Local socket through which agent processes use the Foundry store, since only one
//! process may open it. Every request is a fixed, typed operation made on behalf
//! of the agent slot that holds the token.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use super::models::*;
use super::repo::{Repo, sha256_hex};
use super::sync::{MarkdownSync, Section, WriteBack};
use super::{FoundryDb, FoundryDbError, guard_symlink, private_dir, private_file};

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_HOST_REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CONNECTIONS: usize = 32;
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Below the smallest `sun_path` of the supported systems (104 bytes on macOS).
const MAX_SOCKET_PATH: usize = 100;

/// `.factory/foundry.sock`, or a per-workspace directory under `/tmp` when that
/// path is too long for a socket.
pub fn socket_path(workspace: &Path) -> PathBuf {
    let preferred = workspace.join(".factory").join("foundry.sock");
    if preferred.as_os_str().len() < MAX_SOCKET_PATH {
        return preferred;
    }
    let digest = sha256_hex(workspace.as_os_str().as_encoded_bytes());
    PathBuf::from(format!("/tmp/tandem-foundry-{}", &digest[..16])).join("foundry.sock")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    token: String,
    request: Request,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IpcSection {
    Objectives,
    Testing,
    Security,
    CodeQuality,
}

/// The statuses an agent may set. `MERGED` unblocks dependent tasks, so it is not one.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum AgentStatus {
    InProgress,
    Blocked,
    Done,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    QueryState {},
    TickCheckbox {
        spec: String,
        task: String,
        section: IpcSection,
        index: usize,
    },
    SetStatus {
        spec: String,
        task: String,
        status: AgentStatus,
    },
    SendMessage {
        to_slot: u32,
        kind: MessageKind,
        payload: Value,
        #[serde(default)]
        sprint: Option<String>,
        #[serde(default)]
        task: Option<String>,
    },
    ListMessages {},
    AckMessage {
        id: String,
    },
    KbLookup {
        query: String,
    },
}

type Tokens = Arc<Mutex<HashMap<String, u32>>>;

fn locked(tokens: &Tokens) -> MutexGuard<'_, HashMap<String, u32>> {
    tokens
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn with_id<R: Record + Serialize>(record: &R) -> Result<Value, String> {
    let mut value = serde_json::to_value(record).map_err(|e| e.to_string())?;
    value["id"] = json!(record.id());
    Ok(value)
}

fn all_with_ids<R: Record>(records: &[R]) -> Result<Vec<Value>, String> {
    records.iter().map(with_id).collect()
}

struct Service<D: FoundryDb> {
    repo: Repo<D>,
    sync: Arc<MarkdownSync<D>>,
    tokens: Tokens,
}

impl<D: FoundryDb> Service<D> {
    /// An agent changes only the task its slot is working on.
    async fn require_current_task(&self, slot: u32, spec: &str, task: &str) -> Result<(), String> {
        let wanted = format!("{spec}/{task}");
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(|e| e.to_string())?;
        if slots
            .iter()
            .any(|s| s.slot_index == slot && s.current_task.as_deref() == Some(wanted.as_str()))
        {
            return Ok(());
        }
        Err(format!("slot {slot} is not working on {wanted}"))
    }

    async fn write_back(&self, slot: u32, change: WriteBack) -> Result<Value, String> {
        self.require_current_task(slot, &change.spec, &change.task)
            .await?;
        self.sync
            .write_back_checklist_and_status(change)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Value::Null)
    }

    async fn handle(&self, slot: u32, request: Request) -> Result<Value, String> {
        let db = |e: FoundryDbError| e.to_string();
        match request {
            Request::QueryState {} => {
                let state = self.repo.factory_state().await.map_err(db)?;
                let tasks: Vec<TaskRecord> = self.repo.list().await.map_err(db)?;
                let questions = self.repo.pending_questions().await.map_err(db)?;
                Ok(json!({
                    "factory_state": with_id(&state)?,
                    "tasks": all_with_ids(&tasks)?,
                    "pending_questions": all_with_ids(&questions)?,
                }))
            }
            Request::TickCheckbox {
                spec,
                task,
                section,
                index,
            } => {
                let section = match section {
                    IpcSection::Objectives => Section::Objectives,
                    IpcSection::Testing => Section::Testing,
                    IpcSection::Security => Section::Security,
                    IpcSection::CodeQuality => Section::CodeQuality,
                };
                let change = WriteBack {
                    spec,
                    task,
                    ticks: vec![(section, index)],
                    status: None,
                };
                self.write_back(slot, change).await
            }
            Request::SetStatus { spec, task, status } => {
                let status = match status {
                    // An agent finishing leaves the task coding: the host moves
                    // it on when it opens the pull request.
                    AgentStatus::InProgress | AgentStatus::Done => TaskStatus::Coding,
                    AgentStatus::Blocked => TaskStatus::BlockedUser,
                };
                let change = WriteBack {
                    spec,
                    task,
                    ticks: Vec::new(),
                    status: Some(status),
                };
                self.write_back(slot, change).await
            }
            Request::SendMessage {
                to_slot,
                kind,
                payload,
                sprint,
                task,
            } => {
                let message = AgentMessageRecord {
                    id: String::new(),
                    from_slot: Some(slot),
                    to_slot,
                    sprint,
                    task,
                    kind,
                    payload,
                    status: MessageStatus::Unread,
                    created_at: self.repo.now(),
                };
                let id = self.repo.send_message(message).await.map_err(db)?;
                Ok(json!({ "id": id }))
            }
            Request::ListMessages {} => {
                let messages = self.repo.unread_messages(slot).await.map_err(db)?;
                Ok(Value::Array(all_with_ids(&messages)?))
            }
            Request::AckMessage { id } => {
                self.repo.ack_message(&id, slot).await.map_err(db)?;
                Ok(Value::Null)
            }
            Request::KbLookup { query } => {
                let fingerprint = self.sync.context_fingerprint().map_err(|e| e.to_string())?;
                let entry = self
                    .repo
                    .kb_lookup(&query, &fingerprint)
                    .await
                    .map_err(db)?;
                entry.as_ref().map_or(Ok(Value::Null), with_id)
            }
        }
    }

    async fn reply_to(&self, line: &[u8]) -> Value {
        let outcome = match serde_json::from_slice::<Envelope>(line) {
            Ok(envelope) => {
                let slot = locked(&self.tokens).get(&envelope.token).copied();
                match slot {
                    Some(slot) => self.handle(slot, envelope.request).await,
                    None => Err("unknown token".to_string()),
                }
            }
            Err(e) => Err(format!("invalid request: {e}")),
        };
        match outcome {
            Ok(result) => json!({ "ok": true, "result": result }),
            Err(error) => json!({ "ok": false, "error": error }),
        }
    }

    /// One JSON request per line, one JSON reply per line.
    async fn serve(&self, stream: UnixStream) -> std::io::Result<()> {
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        loop {
            let mut line = Vec::new();
            let mut limited = (&mut reader).take(MAX_REQUEST_BYTES as u64 + 1);
            let Ok(read) = timeout(IDLE_TIMEOUT, limited.read_until(b'\n', &mut line)).await else {
                return Ok(());
            };
            if read? == 0 {
                return Ok(());
            }
            let oversized = line.len() > MAX_REQUEST_BYTES && !line.ends_with(b"\n");
            let reply = if oversized {
                json!({ "ok": false, "error": "request too large" })
            } else {
                self.reply_to(&line).await
            };
            let reply_bytes = format!("{reply}\n");
            let Ok(res) = timeout(WRITE_TIMEOUT, write.write_all(reply_bytes.as_bytes())).await
            else {
                return Ok(());
            };
            res?;
            if oversized {
                // Closing with unread input can reset the connection before the
                // client reads the reply.
                let mut rest = reader.take(16 * MAX_REQUEST_BYTES as u64);
                let mut sink = tokio::io::sink();
                let drain = tokio::io::copy(&mut rest, &mut sink);
                let _ = timeout(Duration::from_secs(1), drain).await;
                return Ok(());
            }
        }
    }
}

/// Makes the socket's directory private and removes a socket a dead process left.
pub(crate) fn prepare_socket(workspace: &Path, path: &Path) -> Result<(), FoundryDbError> {
    let owner = fs::metadata(workspace)?.uid();
    let dir = path.parent().unwrap_or(workspace);
    guard_symlink(dir)?;
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    if fs::symlink_metadata(dir)?.uid() != owner {
        return Err(FoundryDbError::InvalidInput(format!(
            "{} belongs to another user",
            dir.display()
        )));
    }
    private_dir(dir)?;
    guard_symlink(path)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)?,
        Ok(_) => {
            return Err(FoundryDbError::InvalidInput(format!(
                "{} exists and is not a socket",
                path.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Run by the process that holds the database lock, so there is one per workspace.
pub struct IpcServer {
    path: PathBuf,
    tokens: Tokens,
    accept: JoinHandle<()>,
}

impl IpcServer {
    pub async fn start<D: FoundryDb>(
        workspace: &Path,
        repo: Repo<D>,
        sync: Arc<MarkdownSync<D>>,
    ) -> Result<Self, FoundryDbError> {
        let path = socket_path(workspace);
        prepare_socket(workspace, &path)?;
        let listener = UnixListener::bind(&path)?;
        private_file(&path)?;
        let owner = fs::symlink_metadata(&path)?.uid();

        let tokens: Tokens = Arc::default();
        let service = Arc::new(Service {
            repo,
            sync,
            tokens: tokens.clone(),
        });
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let accept = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                while connections.try_join_next().is_some() {}
                if !stream.peer_cred().is_ok_and(|peer| peer.uid() == owner) {
                    continue;
                }
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    continue;
                };
                let service = service.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let _ = service.serve(stream).await;
                });
            }
        });
        Ok(Self {
            path,
            tokens,
            accept,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Issues the token an agent in `slot` sends with each request, replacing any
    /// earlier one for that slot.
    pub fn register_slot(&self, slot: u32) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut tokens = locked(&self.tokens);
        tokens.retain(|_, held| *held != slot);
        tokens.insert(token.clone(), slot);
        token
    }

    pub fn revoke_slot(&self, slot: u32) {
        locked(&self.tokens).retain(|_, held| *held != slot);
    }

    pub async fn shutdown(mut self) {
        self.accept.abort();
        let _ = (&mut self.accept).await;
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.accept.abort();
        let _ = fs::remove_file(&self.path);
    }
}
