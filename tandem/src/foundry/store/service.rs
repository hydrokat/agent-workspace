//! Single-owner workspace store service over the local Unix socket.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use super::bootstrap::{ensure_factory_layout, ensure_host_token, read_host_token};
use super::ipc::{
    MAX_CONNECTIONS, MAX_HOST_REQUEST_BYTES, MAX_REQUEST_BYTES, WRITE_TIMEOUT, prepare_socket,
    socket_path,
};
use super::models::{
    AgentMessageRecord, AgentSlot, MessageKind, MessageStatus, Record, WORKSPACE_META_ID,
    WorkspaceMetaRecord,
};
use super::repo::Repo;
use super::{
    Change, ChangeAction, FoundryDb, FoundryDbError, SearchQuery, SumFilter, SurrealKvDb, Table,
    Write, private_file,
};

pub const SERVICE_PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const SERVICE_START_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServiceStatus {
    pub pid: u32,
    pub protocol_version: u32,
    pub tandem_version: String,
    pub active_clients: usize,
    pub active_writes: usize,
    pub uptime_secs: f64,
    pub schema_version: u32,
    pub workspace_id: Option<String>,
    pub authority: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCas {
    pub table: String,
    pub id: String,
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireWrite {
    pub op: String,
    pub table: String,
    pub id: String,
    #[serde(default)]
    pub doc: Option<Value>,
}

impl WireWrite {
    pub fn from_write(write: &Write) -> Self {
        match write {
            Write::Upsert { table, id, doc } => Self {
                op: "upsert".to_string(),
                table: table.name().to_string(),
                id: id.clone(),
                doc: Some(doc.clone()),
            },
            Write::Delete { table, id } => Self {
                op: "delete".to_string(),
                table: table.name().to_string(),
                id: id.clone(),
                doc: None,
            },
        }
    }

    pub fn into_write(self) -> Result<Write, String> {
        let table = parse_table(&self.table)?;
        match self.op.as_str() {
            "upsert" => Ok(Write::Upsert {
                table,
                id: self.id,
                doc: self
                    .doc
                    .ok_or_else(|| "upsert write requires doc".to_string())?,
            }),
            "delete" => Ok(Write::Delete { table, id: self.id }),
            other => Err(format!("unknown write op {other:?}")),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WireSumFilter {
    #[serde(default)]
    pub equals: Option<(String, String)>,
    #[serde(default)]
    pub since: Option<(String, f64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireChange {
    pub table: String,
    pub id: String,
    pub action: String,
    pub doc: Value,
}

impl WireChange {
    pub fn from_change(change: Change) -> Self {
        let action = match change.action {
            ChangeAction::Create => "create",
            ChangeAction::Update => "update",
            ChangeAction::Delete => "delete",
        };
        Self {
            table: change.table.name().to_string(),
            id: change.id,
            action: action.to_string(),
            doc: change.doc,
        }
    }

    pub fn into_change(self) -> Result<Change, String> {
        let table = parse_table(&self.table)?;
        let action = match self.action.as_str() {
            "create" => ChangeAction::Create,
            "update" => ChangeAction::Update,
            "delete" => ChangeAction::Delete,
            other => return Err(format!("unknown change action {other:?}")),
        };
        Ok(Change {
            table,
            id: self.id,
            action,
            doc: self.doc,
        })
    }
}

pub(crate) fn parse_table(name: &str) -> Result<Table, String> {
    Table::ALL
        .into_iter()
        .find(|t| t.name() == name)
        .ok_or_else(|| format!("unknown table {name:?}"))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    token: String,
    #[serde(default)]
    client_version: Option<String>,
    request: Request,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status {},
    Stop {},
    DbUpsert {
        table: String,
        id: String,
        doc: Value,
    },
    DbGet {
        table: String,
        id: String,
    },
    DbList {
        table: String,
    },
    DbDelete {
        table: String,
        id: String,
    },
    DbApply {
        writes: Vec<WireWrite>,
        #[serde(default)]
        checks: Vec<WireCas>,
    },
    DbSum {
        table: String,
        fields: Vec<String>,
        #[serde(default)]
        filter: WireSumFilter,
    },
    DbWatch {
        tables: Vec<String>,
    },
    DbSearch {
        query: SearchQuery,
    },
    RegisterSlot {
        slot: u32,
    },
    RevokeSlot {
        slot: u32,
    },
    QueryState {},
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
}

enum Caller {
    Host,
    Worker { slot: u32 },
}

type SlotTokens = Arc<Mutex<HashMap<String, u32>>>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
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

struct WritePermit(Arc<AtomicUsize>);

impl Drop for WritePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct ClientPermit(Arc<AtomicUsize>, Arc<Mutex<Instant>>);

impl Drop for ClientPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
        *locked(&self.1) = Instant::now();
    }
}

struct Inner<D: FoundryDb> {
    repo: Repo<D>,
    host_token: String,
    slot_tokens: SlotTokens,
    started_at: Instant,
    active_clients: Arc<AtomicUsize>,
    active_writes: Arc<AtomicUsize>,
    last_activity: Arc<Mutex<Instant>>,
    shutdown_tx: watch::Sender<bool>,
}

impl<D: FoundryDb> Inner<D> {
    fn touch(&self) {
        *locked(&self.last_activity) = Instant::now();
    }

    fn begin_write(&self) -> WritePermit {
        self.active_writes.fetch_add(1, Ordering::SeqCst);
        WritePermit(self.active_writes.clone())
    }

    fn authenticate(&self, token: &str) -> Option<Caller> {
        if constant_time_eq(token.as_bytes(), self.host_token.as_bytes()) {
            return Some(Caller::Host);
        }
        locked(&self.slot_tokens)
            .get(token)
            .copied()
            .map(|slot| Caller::Worker { slot })
    }

    async fn status(&self) -> Result<ServiceStatus, String> {
        let schema_version = self
            .repo
            .schema_version()
            .await
            .map_err(|e| e.to_string())?;
        let meta = self
            .repo
            .get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
            .await
            .map_err(|e| e.to_string())?;
        let authority = meta.as_ref().and_then(|m| {
            serde_json::to_value(m.authority)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
        });
        Ok(ServiceStatus {
            pid: std::process::id(),
            protocol_version: SERVICE_PROTOCOL_VERSION,
            tandem_version: env!("CARGO_PKG_VERSION").to_string(),
            active_clients: self.active_clients.load(Ordering::SeqCst),
            active_writes: self.active_writes.load(Ordering::SeqCst),
            uptime_secs: self.started_at.elapsed().as_secs_f64(),
            schema_version,
            workspace_id: meta.map(|m| m.workspace_id),
            authority,
        })
    }

    async fn handle_host(&self, request: Request) -> Result<Value, String> {
        let db_err = |e: FoundryDbError| e.to_string();
        match request {
            Request::Status {} => {
                let status = self.status().await?;
                serde_json::to_value(status).map_err(|e| e.to_string())
            }
            Request::Stop {} => {
                let _ = self.shutdown_tx.send(true);
                Ok(json!({ "stopping": true }))
            }
            Request::DbUpsert { table, id, doc } => {
                let _w = self.begin_write();
                let table = parse_table(&table)?;
                self.repo
                    .db()
                    .upsert(table, &id, doc)
                    .await
                    .map_err(db_err)?;
                Ok(Value::Null)
            }
            Request::DbGet { table, id } => {
                let table = parse_table(&table)?;
                let found = self.repo.db().get(table, &id).await.map_err(db_err)?;
                Ok(found.unwrap_or(Value::Null))
            }
            Request::DbList { table } => {
                let table = parse_table(&table)?;
                let rows = self.repo.db().list(table).await.map_err(db_err)?;
                let items: Vec<Value> = rows
                    .into_iter()
                    .map(|(id, doc)| json!({ "id": id, "doc": doc }))
                    .collect();
                Ok(Value::Array(items))
            }
            Request::DbDelete { table, id } => {
                let _w = self.begin_write();
                let table = parse_table(&table)?;
                self.repo.db().delete(table, &id).await.map_err(db_err)?;
                Ok(Value::Null)
            }
            Request::DbApply { writes, checks } => {
                let _w = self.begin_write();
                let _guard = self.repo.write_guard().await;
                for check in checks {
                    let table = parse_table(&check.table)?;
                    let current = self.repo.db().get(table, &check.id).await.map_err(db_err)?;
                    let actual_rev = current
                        .as_ref()
                        .and_then(|doc| doc.get("revision"))
                        .and_then(Value::as_u64);
                    if actual_rev != check.expected_revision {
                        return Err(format!(
                            "document {:?} conflict: expected revision {:?}, current revision is {:?}",
                            check.id, check.expected_revision, actual_rev
                        ));
                    }
                }
                let decoded: Vec<Write> = writes
                    .into_iter()
                    .map(WireWrite::into_write)
                    .collect::<Result<_, _>>()?;
                self.repo.db().apply(decoded).await.map_err(db_err)?;
                Ok(Value::Null)
            }
            Request::DbSum {
                table,
                fields,
                filter,
            } => {
                let table = parse_table(&table)?;
                let static_fields: Vec<&'static str> = fields
                    .iter()
                    .map(|f| leak_known_field(f))
                    .collect::<Result<_, _>>()?;
                let equals = match filter.equals {
                    Some((field, val)) => Some((leak_known_field(&field)?, val)),
                    None => None,
                };
                let since = match filter.since {
                    Some((field, val)) => Some((leak_known_field(&field)?, val)),
                    None => None,
                };
                let totals = self
                    .repo
                    .db()
                    .sum(table, &static_fields, &SumFilter { equals, since })
                    .await
                    .map_err(db_err)?;
                serde_json::to_value(totals).map_err(|e| e.to_string())
            }
            Request::RegisterSlot { slot } => {
                let token = uuid::Uuid::new_v4().simple().to_string();
                let mut tokens = locked(&self.slot_tokens);
                tokens.retain(|_, held| *held != slot);
                tokens.insert(token.clone(), slot);
                Ok(json!({ "token": token }))
            }
            Request::RevokeSlot { slot } => {
                locked(&self.slot_tokens).retain(|_, held| *held != slot);
                Ok(Value::Null)
            }
            Request::DbWatch { .. } => Err("watch must be handled on its stream".to_string()),
            Request::DbSearch { query } => {
                let hits = self.repo.db().search(&query).await.map_err(db_err)?;
                serde_json::to_value(hits).map_err(|e| e.to_string())
            }
            Request::QueryState {}
            | Request::SendMessage { .. }
            | Request::ListMessages {}
            | Request::AckMessage { .. } => self.handle_worker(0, request).await,
        }
    }

    async fn handle_worker(&self, slot: u32, request: Request) -> Result<Value, String> {
        let db_err = |e: FoundryDbError| e.to_string();
        match request {
            Request::QueryState {} => {
                let state = self.repo.factory_state().await.map_err(db_err)?;
                let tasks: Vec<crate::foundry::store::models::TaskRecord> =
                    self.repo.list().await.map_err(db_err)?;
                let questions = self.repo.pending_questions().await.map_err(db_err)?;
                let slots: Vec<AgentSlot> = self.repo.list().await.map_err(db_err)?;
                Ok(json!({
                    "factory_state": with_id(&state)?,
                    "tasks": all_with_ids(&tasks)?,
                    "pending_questions": all_with_ids(&questions)?,
                    "slots": all_with_ids(&slots)?,
                }))
            }
            Request::SendMessage {
                to_slot,
                kind,
                payload,
                sprint,
                task,
            } => {
                let _w = self.begin_write();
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
                let id = self.repo.send_message(message).await.map_err(db_err)?;
                Ok(json!({ "id": id }))
            }
            Request::ListMessages {} => {
                let messages = self.repo.unread_messages(slot).await.map_err(db_err)?;
                Ok(Value::Array(all_with_ids(&messages)?))
            }
            Request::AckMessage { id } => {
                let _w = self.begin_write();
                self.repo.ack_message(&id, slot).await.map_err(db_err)?;
                Ok(Value::Null)
            }
            _ => Err("worker token cannot call host operation".to_string()),
        }
    }

    async fn serve(&self, stream: UnixStream, mut shutdown_rx: watch::Receiver<bool>) {
        self.active_clients.fetch_add(1, Ordering::SeqCst);
        self.touch();
        let _client_permit = ClientPermit(self.active_clients.clone(), self.last_activity.clone());

        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);

        loop {
            let mut line = Vec::new();
            let mut limited = (&mut reader).take(MAX_HOST_REQUEST_BYTES as u64 + 1);
            let read_result = tokio::select! {
                res = timeout(READ_TIMEOUT, limited.read_until(b'\n', &mut line)) => res,
                _ = shutdown_rx.changed() => break,
            };
            let Ok(Ok(n)) = read_result else {
                break;
            };
            if n == 0 {
                break;
            }
            self.touch();

            let oversized_host = line.len() > MAX_HOST_REQUEST_BYTES && !line.ends_with(b"\n");
            if oversized_host {
                let _ = write_reply(
                    &mut write,
                    &json!({ "ok": false, "error": "request too large" }),
                )
                .await;
                break;
            }

            let envelope = match serde_json::from_slice::<Envelope>(&line) {
                Ok(env) => env,
                Err(e) => {
                    let _ = write_reply(
                        &mut write,
                        &json!({ "ok": false, "error": format!("invalid request: {e}") }),
                    )
                    .await;
                    continue;
                }
            };

            let Some(caller) = self.authenticate(&envelope.token) else {
                let _ = write_reply(
                    &mut write,
                    &json!({ "ok": false, "error": "unknown token" }),
                )
                .await;
                continue;
            };

            if matches!(caller, Caller::Worker { .. }) && line.len() > MAX_REQUEST_BYTES {
                let _ = write_reply(
                    &mut write,
                    &json!({ "ok": false, "error": "request too large" }),
                )
                .await;
                continue;
            }

            if let Request::DbWatch { tables } = envelope.request {
                if !matches!(caller, Caller::Host) {
                    let _ = write_reply(
                        &mut write,
                        &json!({ "ok": false, "error": "worker token cannot call host operation" }),
                    )
                    .await;
                    continue;
                }
                let parsed: Result<Vec<Table>, String> =
                    tables.iter().map(|t| parse_table(t)).collect();
                let parsed = match parsed {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = write_reply(&mut write, &json!({ "ok": false, "error": e })).await;
                        continue;
                    }
                };
                let mut stream = match self.repo.db().watch(&parsed).await {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = write_reply(
                            &mut write,
                            &json!({ "ok": false, "error": e.to_string() }),
                        )
                        .await;
                        continue;
                    }
                };
                if write_reply(
                    &mut write,
                    &json!({ "ok": true, "result": { "subscribed": true } }),
                )
                .await
                .is_err()
                {
                    break;
                }
                loop {
                    tokio::select! {
                        maybe_change = stream.recv() => {
                            let Some(change) = maybe_change else {
                                return;
                            };
                            let wire = WireChange::from_change(change);
                            if write_reply(&mut write, &json!({ "event": wire })).await.is_err() {
                                return;
                            }
                        }
                        _ = shutdown_rx.changed() => return,
                    }
                }
            }

            let outcome = match caller {
                Caller::Host => {
                    let _ = envelope.client_version;
                    self.handle_host(envelope.request).await
                }
                Caller::Worker { slot } => self.handle_worker(slot, envelope.request).await,
            };
            let reply = match outcome {
                Ok(result) => json!({ "ok": true, "result": result }),
                Err(error) => json!({ "ok": false, "error": error }),
            };
            if write_reply(&mut write, &reply).await.is_err() {
                break;
            }
        }
    }
}

async fn write_reply(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    reply: &Value,
) -> Result<(), ()> {
    let payload = format!("{reply}\n");
    match timeout(WRITE_TIMEOUT, write.write_all(payload.as_bytes())).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Only fields the store schema sums over are allowed, avoiding unbounded leaks.
fn leak_known_field(name: &str) -> Result<&'static str, String> {
    const KNOWN: &[&str] = &[
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "cost_usd",
        "tokens_used",
        "at",
        "sprint",
        "task",
        "model",
        "slot",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|known| *known == name)
        .ok_or_else(|| format!("unsupported sum field {name:?}"))
}

pub struct StoreService {
    path: PathBuf,
    host_token: String,
    active_writes: Arc<AtomicUsize>,
    shutdown_tx: watch::Sender<bool>,
    accept: JoinHandle<()>,
    reaper: JoinHandle<()>,
}

fn workspace_declares_store(workspace: &Path) -> Result<bool, FoundryDbError> {
    let ws_cfg = workspace.join(".factory").join("workspace.json");
    if let Ok(meta) = fs::symlink_metadata(&ws_cfg)
        && meta.file_type().is_file()
    {
        let raw = fs::read_to_string(&ws_cfg)?;
        let val: Value = serde_json::from_str(&raw)?;
        if let Some(auth) = val.get("authority").and_then(Value::as_str) {
            return Ok(auth == "store");
        }
        return Ok(false);
    }
    let aw_dir = workspace.join(".agent-workspace");
    if fs::symlink_metadata(&aw_dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(false);
    }
    let manifest = aw_dir.join("manifest.json");
    if fs::symlink_metadata(&manifest).is_ok_and(|m| m.file_type().is_file()) {
        let raw = fs::read_to_string(&manifest)?;
        let val: Value = serde_json::from_str(&raw)?;
        return Ok(val.get("authority").and_then(Value::as_str) == Some("store"));
    }
    Ok(false)
}

async fn bootstrap_seed_if_declared(
    workspace: &Path,
    repo: &Repo<SurrealKvDb>,
) -> Result<(), FoundryDbError> {
    use super::documents::{DocWriteOp, DocumentError, DocumentStore, ExpectedRevision};
    use super::models::{Actor, ActorKind, DocumentKind, DocumentMediaType, WorkspaceAuthority};

    if !workspace_declares_store(workspace)? {
        return Ok(());
    }
    let aw_dir = workspace.join(".agent-workspace");
    if fs::symlink_metadata(&aw_dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(());
    }
    let seed_root = aw_dir.join("seed");
    if !fs::symlink_metadata(&seed_root).is_ok_and(|m| m.file_type().is_dir()) {
        return Ok(());
    }

    let store = DocumentStore::new(repo.clone());
    let actor = Actor {
        kind: ActorKind::System,
        id: "seed-import".to_string(),
    };
    let mut all_ok = true;
    let mut imported = 0usize;
    let mut stack = vec![seed_root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            all_ok = false;
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                all_ok = false;
                continue;
            };
            if meta.file_type().is_symlink() {
                all_ok = false;
                continue;
            }
            if meta.file_type().is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.file_type().is_file() || meta.len() as usize > super::MAX_DOCUMENT_BYTES {
                all_ok = false;
                continue;
            }
            let Ok(rel) = path.strip_prefix(&seed_root) else {
                all_ok = false;
                continue;
            };
            let id = rel.to_string_lossy().replace('\\', "/");
            let Ok(body) = fs::read_to_string(&path) else {
                all_ok = false;
                continue;
            };
            let kind = if id.starts_with("knowledgebase/") {
                if id.ends_with("/README.md") || id == "knowledgebase/README.md" {
                    DocumentKind::KbIndex
                } else {
                    DocumentKind::KbNote
                }
            } else if id.starts_with("sprints/") {
                DocumentKind::SprintDoc
            } else if id.starts_with("specs/") && id.ends_with("/impl.md") {
                DocumentKind::SpecImpl
            } else {
                DocumentKind::Other
            };
            let op = DocWriteOp {
                id,
                kind,
                media_type: DocumentMediaType::Markdown,
                body,
                meta: json!({ "source": "seed" }),
                expected: ExpectedRevision::CreateOnly,
            };
            match store.put(op, actor.clone()).await {
                Ok(_) => {
                    imported += 1;
                    let _ = fs::remove_file(&path);
                }
                Err(DocumentError::Conflict { .. }) => {
                    let _ = fs::remove_file(&path);
                }
                Err(DocumentError::Db(err)) => return Err(err),
                Err(_) => {
                    all_ok = false;
                }
            }
        }
    }
    if all_ok {
        let _ = fs::remove_dir_all(&seed_root);
        if let Some(mut meta) = repo.get::<WorkspaceMetaRecord>(WORKSPACE_META_ID).await?
            && meta.authority != WorkspaceAuthority::Store
        {
            meta.authority = WorkspaceAuthority::Store;
            repo.put(meta).await?;
            let _ = repo
                .audit(
                    actor,
                    "store.seed_bootstrapped",
                    WORKSPACE_META_ID,
                    json!({ "imported": imported, "authority": "store" }),
                )
                .await;
        }
    }
    Ok(())
}

impl StoreService {
    pub async fn start(workspace: &Path, idle_timeout: Duration) -> Result<Self, FoundryDbError> {
        let factory_dir = ensure_factory_layout(workspace)?;
        let host_token = ensure_host_token(workspace)?;
        let db = Arc::new(SurrealKvDb::open(&factory_dir).await?);
        let repo = Repo::new(db.clone());
        if let Err(err) = bootstrap_seed_if_declared(workspace, &repo).await {
            drop(repo);
            if let Ok(owned) = Arc::try_unwrap(db) {
                owned.close().await;
            }
            return Err(err);
        }
        let path = socket_path(workspace);
        if let Err(err) = prepare_socket(workspace, &path) {
            drop(repo);
            if let Ok(owned) = Arc::try_unwrap(db) {
                owned.close().await;
            }
            return Err(err);
        }
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(err) => {
                drop(repo);
                if let Ok(owned) = Arc::try_unwrap(db) {
                    owned.close().await;
                }
                return Err(err.into());
            }
        };
        private_file(&path)?;
        let owner = std::os::unix::fs::MetadataExt::uid(&fs::symlink_metadata(&path)?);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let active_clients = Arc::new(AtomicUsize::new(0));
        let active_writes = Arc::new(AtomicUsize::new(0));
        let last_activity = Arc::new(Mutex::new(Instant::now()));

        let inner = Arc::new(Inner {
            repo,
            host_token: host_token.clone(),
            slot_tokens: Arc::default(),
            started_at: Instant::now(),
            active_clients: active_clients.clone(),
            active_writes: active_writes.clone(),
            last_activity: last_activity.clone(),
            shutdown_tx: shutdown_tx.clone(),
        });

        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut accept_shutdown = shutdown_rx.clone();
        let inner_accept = inner.clone();
        let accept = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                let accepted = tokio::select! {
                    res = listener.accept() => res,
                    _ = accept_shutdown.changed() => break,
                };
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                while connections.try_join_next().is_some() {}
                if !stream.peer_cred().is_ok_and(|peer| peer.uid() == owner) {
                    continue;
                }
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    continue;
                };
                let inner = inner_accept.clone();
                let rx = accept_shutdown.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    inner.serve(stream, rx).await;
                });
            }
            let wait_deadline = Instant::now() + Duration::from_secs(10);
            while !connections.is_empty() && Instant::now() < wait_deadline {
                let _ = timeout(Duration::from_millis(200), connections.join_next()).await;
            }
        });

        let reaper_tx = shutdown_tx.clone();
        let mut reaper_rx = shutdown_rx;
        let reaper_writes = active_writes.clone();
        let reaper = tokio::spawn(async move {
            let check = idle_timeout
                .min(Duration::from_millis(250))
                .max(Duration::from_millis(20));
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(check) => {
                        let idle = active_clients.load(Ordering::SeqCst) == 0
                            && reaper_writes.load(Ordering::SeqCst) == 0
                            && locked(&last_activity).elapsed() >= idle_timeout;
                        if idle {
                            let _ = reaper_tx.send(true);
                            break;
                        }
                    }
                    _ = reaper_rx.changed() => break,
                }
            }
        });

        Ok(Self {
            path,
            host_token,
            active_writes,
            shutdown_tx,
            accept,
            reaper,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn host_token(&self) -> &str {
        &self.host_token
    }

    pub fn request_stop(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn stop_handle(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    pub async fn wait_for_shutdown(mut self) {
        let mut rx = self.shutdown_tx.subscribe();
        if !*rx.borrow() {
            let _ = rx.changed().await;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.active_writes.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = (&mut self.accept).await;
        self.reaper.abort();
        let _ = (&mut self.reaper).await;
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for StoreService {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.accept.abort();
        self.reaper.abort();
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Clone)]
pub struct StoreClient {
    path: PathBuf,
    token: String,
}

impl StoreClient {
    pub fn connect(workspace: &Path) -> Result<Self, FoundryDbError> {
        let path = socket_path(workspace);
        let token = read_host_token(workspace)?;
        Ok(Self { path, token })
    }

    pub fn with_token(path: PathBuf, token: String) -> Self {
        Self { path, token }
    }

    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    pub async fn call(&self, request: &Request) -> Result<Value, FoundryDbError> {
        let stream = timeout(Duration::from_secs(5), UnixStream::connect(&self.path))
            .await
            .map_err(|_| FoundryDbError::Backend("store service connection timed out".to_string()))?
            .map_err(FoundryDbError::Io)?;
        let (read, mut write) = stream.into_split();
        let envelope = json!({
            "token": self.token,
            "client_version": env!("CARGO_PKG_VERSION"),
            "request": request,
        });
        let payload = format!("{envelope}\n");
        timeout(WRITE_TIMEOUT, write.write_all(payload.as_bytes()))
            .await
            .map_err(|_| FoundryDbError::Backend("store service write timed out".to_string()))??;
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        timeout(READ_TIMEOUT, reader.read_line(&mut line))
            .await
            .map_err(|_| FoundryDbError::Backend("store service read timed out".to_string()))??;
        let parsed: Value = serde_json::from_str(line.trim())?;
        if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
        }
        let message = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown store service error");
        Err(FoundryDbError::Backend(message.to_string()))
    }

    pub async fn status(&self) -> Result<ServiceStatus, FoundryDbError> {
        let value = self.call(&Request::Status {}).await?;
        Ok(serde_json::from_value(value)?)
    }

    pub async fn stop(&self) -> Result<(), FoundryDbError> {
        let _ = self.call(&Request::Stop {}).await?;
        Ok(())
    }

    pub async fn subscribe(&self, tables: &[Table]) -> Result<UnixStream, FoundryDbError> {
        let stream = timeout(Duration::from_secs(5), UnixStream::connect(&self.path))
            .await
            .map_err(|_| FoundryDbError::Backend("store service connection timed out".to_string()))?
            .map_err(FoundryDbError::Io)?;
        let (read, mut write) = stream.into_split();
        let names: Vec<&'static str> = tables.iter().map(|t| t.name()).collect();
        let envelope = json!({
            "token": self.token,
            "client_version": env!("CARGO_PKG_VERSION"),
            "request": { "op": "db_watch", "tables": names },
        });
        let payload = format!("{envelope}\n");
        timeout(WRITE_TIMEOUT, write.write_all(payload.as_bytes()))
            .await
            .map_err(|_| FoundryDbError::Backend("store service write timed out".to_string()))??;
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        timeout(READ_TIMEOUT, reader.read_line(&mut line))
            .await
            .map_err(|_| FoundryDbError::Backend("store service read timed out".to_string()))??;
        let parsed: Value = serde_json::from_str(line.trim())?;
        if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
            let message = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("subscribe failed");
            return Err(FoundryDbError::Backend(message.to_string()));
        }
        let read = reader.into_inner();
        read.reunite(write)
            .map_err(|e| FoundryDbError::Backend(e.to_string()))
    }
}

/// Ensures a service is reachable and matches `expected_version`. Restarts an
/// outdated service only when it has no active writes.
pub async fn ensure_service_running_with<F>(
    workspace: &Path,
    expected_version: &str,
    mut spawn_fn: F,
) -> Result<StoreClient, FoundryDbError>
where
    F: FnMut(&Path) -> Result<(), FoundryDbError>,
{
    let _ = ensure_host_token(workspace)?;
    let client = StoreClient::connect(workspace)?;
    if let Ok(status) = client.status().await {
        if status.tandem_version == expected_version {
            return Ok(client);
        }
        if status.active_writes > 0 {
            return Err(FoundryDbError::Backend(format!(
                "store service version {} differs from {expected_version}, \
                 but {} write(s) are running; retry when idle",
                status.tandem_version, status.active_writes
            )));
        }
        let _ = client.stop().await;
        let stop_deadline = Instant::now() + SERVICE_START_TIMEOUT;
        while Instant::now() < stop_deadline {
            if client.status().await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    spawn_fn(workspace)?;
    let deadline = Instant::now() + SERVICE_START_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(client) = StoreClient::connect(workspace)
            && client.status().await.is_ok()
        {
            return Ok(client);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(FoundryDbError::Backend(
        "store service did not become ready within 10 s".to_string(),
    ))
}
