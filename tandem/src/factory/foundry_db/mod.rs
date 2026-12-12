//! Storage for The Foundry: a record-level port over embedded SurrealDB, so only
//! `surreal.rs` knows which database sits behind it.

pub mod bootstrap;
mod fake;
#[cfg(unix)]
pub mod ipc;
pub mod live;
mod markdown;
pub mod migrate;
pub mod models;
pub mod repo;
mod schema;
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
}

impl Table {
    pub const ALL: [Table; 11] = [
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
        }
    }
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

    /// Changes committed after this call returns.
    fn watch(
        &self,
        tables: &[Table],
    ) -> impl Future<Output = Result<ChangeStream, FoundryDbError>> + Send;
}

pub(crate) fn validate_id(id: &str) -> Result<(), FoundryDbError> {
    if id.is_empty() || id.len() > MAX_RECORD_ID_BYTES || id.chars().any(char::is_control) {
        return Err(FoundryDbError::InvalidInput(format!(
            "record id must be 1 to {MAX_RECORD_ID_BYTES} bytes with no control characters"
        )));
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
