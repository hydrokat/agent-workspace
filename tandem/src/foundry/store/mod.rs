//! Storage for The Foundry: a record-level port over embedded SurrealDB, so only
//! `surreal.rs` knows which database sits behind it.

pub mod backup;
pub mod bootstrap;
#[cfg(unix)]
pub mod client;
pub mod documents;
mod fake;
#[cfg(unix)]
pub mod ipc;
pub mod live;
pub mod manifest;
mod markdown;
pub mod migrate;
pub mod models;
pub mod repo;
mod schema;
#[cfg(unix)]
pub mod service;
mod surreal;
pub mod sync;

use std::future::Future;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::factory::events::{reject_if_symlink, set_private_dir_mode, set_private_file_mode};

pub use fake::FakeFoundryDb;
pub use schema::SCHEMA;
pub use surreal::SurrealKvDb;

pub(crate) const CHANGE_BUFFER: usize = 1024;
pub const MAX_RECORD_ID_BYTES: usize = 256;
pub const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_QUERY_BYTES: usize = 512;
pub const MAX_SEARCH_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchQuery {
    pub query: String,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub id: String,
    pub document: String,
    pub kind: String,
    pub title: String,
    pub heading_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Table {
    FactoryState,
    Spec,
    Sprint,
    Task,
    Question,
    AgentSlot,
    WorkerRun,
    PullRequest,
    KbQueryCache,
    AgentMessage,
    AuditLog,
    SchemaVersion,
    TokenLedger,
    ReviewCycle,
    DeployRun,
    Idea,
    Document,
    DocumentRevision,
    WorkspaceMeta,
    KbChunk,
    DocLink,
    Repo,
    FoundryTuiState,
    Staffing,
}

impl Table {
    pub const ALL: [Table; 24] = [
        Table::FactoryState,
        Table::Spec,
        Table::Sprint,
        Table::Task,
        Table::Question,
        Table::AgentSlot,
        Table::WorkerRun,
        Table::PullRequest,
        Table::KbQueryCache,
        Table::AgentMessage,
        Table::AuditLog,
        Table::SchemaVersion,
        Table::TokenLedger,
        Table::ReviewCycle,
        Table::DeployRun,
        Table::Idea,
        Table::Document,
        Table::DocumentRevision,
        Table::WorkspaceMeta,
        Table::KbChunk,
        Table::DocLink,
        Table::Repo,
        Table::FoundryTuiState,
        Table::Staffing,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Table::FactoryState => "factory_state",
            Table::Spec => "spec",
            Table::Sprint => "sprint",
            Table::Task => "task",
            Table::Question => "question",
            Table::AgentSlot => "agent_slot",
            Table::WorkerRun => "worker_run",
            Table::PullRequest => "pull_request",
            Table::KbQueryCache => "kb_query_cache",
            Table::AgentMessage => "agent_message",
            Table::AuditLog => "audit_log",
            Table::SchemaVersion => "schema_version",
            Table::TokenLedger => "token_ledger",
            Table::ReviewCycle => "review_cycle",
            Table::DeployRun => "deploy_run",
            Table::Idea => "idea",
            Table::Document => "document",
            Table::DocumentRevision => "document_revision",
            Table::WorkspaceMeta => "workspace_meta",
            Table::KbChunk => "kb_chunk",
            Table::DocLink => "doc_link",
            Table::Repo => "repo",
            Table::FoundryTuiState => "foundry_tui_state",
            Table::Staffing => "staffing",
        }
    }
}

/// One write of a batch that `FoundryDb::apply` makes all or nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    Upsert {
        table: Table,
        id: String,
        doc: Value,
    },
    Delete {
        table: Table,
        id: String,
    },
}

/// The most writes one batch may hold, so a transaction stays bounded.
pub const MAX_BATCH_WRITES: usize = 10_000;

/// Which records `FoundryDb::sum` adds up: all of them, or those whose `equals`
/// field holds the value and whose `since` field is at least the number.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SumFilter {
    pub equals: Option<(&'static str, String)>,
    pub since: Option<(&'static str, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeAction {
    Create,
    Update,
    Delete,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub table: Table,
    pub id: String,
    pub action: ChangeAction,
    pub doc: Value,
}

/// Dropping the stream ends the underlying subscriptions.
pub struct ChangeStream {
    receiver: mpsc::Receiver<Change>,
    _forwarders: JoinSet<()>,
}

impl ChangeStream {
    pub(crate) fn new(receiver: mpsc::Receiver<Change>, forwarders: JoinSet<()>) -> Self {
        Self {
            receiver,
            _forwarders: forwarders,
        }
    }

    pub async fn recv(&mut self) -> Option<Change> {
        self.receiver.recv().await
    }

    pub fn try_recv(&mut self) -> Option<Change> {
        self.receiver.try_recv().ok()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FoundryDbError {
    #[error("the Foundry database is already open by another process ({})", .0.display())]
    DatabaseLocked(PathBuf),
    #[error("refusing to follow symlink at {}", .0.display())]
    Symlink(PathBuf),
    #[error("{0}")]
    InvalidInput(String),
    #[error("database error: {0}")]
    Backend(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// The revision a check compares: `None` expects no record at all, and a record
/// without one counts as 0.
pub(crate) fn revision_of(doc: &Value) -> u64 {
    doc.get("revision").and_then(Value::as_u64).unwrap_or(0)
}

/// How an [`FoundryDb::apply_checked`] that lost to another writer is worded, by
/// the store service too.
pub(crate) const CONFLICT: &str = "conflict: expected revision";

impl FoundryDbError {
    /// Another writer changed a checked record first: read again and retry.
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Backend(text) | Self::InvalidInput(text) if text.contains(CONFLICT))
    }
}

/// Records are JSON objects keyed by table and string id. Top-level `null`
/// fields are stored as absent.
pub trait FoundryDb: Send + Sync + 'static {
    fn upsert(
        &self,
        table: Table,
        id: &str,
        doc: Value,
    ) -> impl Future<Output = Result<(), FoundryDbError>> + Send;

    fn get(
        &self,
        table: Table,
        id: &str,
    ) -> impl Future<Output = Result<Option<Value>, FoundryDbError>> + Send;

    /// All records of a table, ordered by id.
    fn list(
        &self,
        table: Table,
    ) -> impl Future<Output = Result<Vec<(String, Value)>, FoundryDbError>> + Send;

    fn delete(
        &self,
        table: Table,
        id: &str,
    ) -> impl Future<Output = Result<(), FoundryDbError>> + Send;

    /// Applies every write or none of them.
    fn apply(&self, writes: Vec<Write>) -> impl Future<Output = Result<(), FoundryDbError>> + Send;

    /// Applies `writes` atomically only if every `(table, id, expected_revision)` check matches.
    fn apply_checked(
        &self,
        writes: Vec<Write>,
        _checks: Vec<(Table, String, Option<u64>)>,
    ) -> impl Future<Output = Result<(), FoundryDbError>> + Send {
        self.apply(writes)
    }

    /// The sum of each numeric field over the records the filter selects, computed
    /// by the database. A field that is missing or not a number counts as 0.
    fn sum(
        &self,
        table: Table,
        fields: &[&'static str],
        filter: &SumFilter,
    ) -> impl Future<Output = Result<Vec<f64>, FoundryDbError>> + Send;

    /// Changes committed after this call returns.
    fn watch(
        &self,
        tables: &[Table],
    ) -> impl Future<Output = Result<ChangeStream, FoundryDbError>> + Send;

    /// Ranked full-text search across indexed passages.
    fn search(
        &self,
        query: &SearchQuery,
    ) -> impl Future<Output = Result<Vec<SearchHit>, FoundryDbError>> + Send;
}

pub(crate) fn validate_id(id: &str) -> Result<(), FoundryDbError> {
    if id.is_empty() || id.len() > MAX_RECORD_ID_BYTES || id.chars().any(char::is_control) {
        return Err(FoundryDbError::InvalidInput(format!(
            "record id must be 1 to {MAX_RECORD_ID_BYTES} bytes with no control characters"
        )));
    }
    Ok(())
}

/// Field names are written into queries, so only plain lowercase names pass.
pub(crate) fn validate_field(name: &str) -> Result<(), FoundryDbError> {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    if plain {
        return Ok(());
    }
    Err(FoundryDbError::InvalidInput(format!(
        "field name {name:?} is not a plain lowercase name"
    )))
}

pub(crate) fn check_batch(writes: &[Write]) -> Result<(), FoundryDbError> {
    if writes.len() > MAX_BATCH_WRITES {
        return Err(FoundryDbError::InvalidInput(format!(
            "a batch holds at most {MAX_BATCH_WRITES} writes"
        )));
    }
    for write in writes {
        match write {
            Write::Upsert { id, doc, .. } => {
                validate_id(id)?;
                if !doc.is_object() {
                    return Err(FoundryDbError::InvalidInput(
                        "record must be a JSON object".to_string(),
                    ));
                }
            }
            Write::Delete { id, .. } => validate_id(id)?,
        }
    }
    Ok(())
}

pub(crate) fn storable(doc: Value) -> Result<Value, FoundryDbError> {
    let Value::Object(mut map) = doc else {
        return Err(FoundryDbError::InvalidInput(
            "record must be a JSON object".to_string(),
        ));
    };
    map.retain(|key, value| key != "id" && !value.is_null());
    Ok(Value::Object(map))
}

pub(crate) fn guard_symlink(path: &Path) -> Result<(), FoundryDbError> {
    reject_if_symlink(path).map_err(|_| FoundryDbError::Symlink(path.to_path_buf()))
}

/// Creates `dir` if needed and limits it to its owner.
pub(crate) fn private_dir(dir: &Path) -> Result<(), FoundryDbError> {
    std::fs::create_dir_all(dir)?;
    set_private_dir_mode(dir).map_err(|e| FoundryDbError::Backend(e.to_string()))
}

pub(crate) fn private_file(path: &Path) -> Result<(), FoundryDbError> {
    set_private_file_mode(path).map_err(|e| FoundryDbError::Backend(e.to_string()))
}
