//! The only file that may use the database crate (`tests/tos_guard.rs`).

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::Value;
use surrealdb::Surreal;
use surrealdb::engine::local::{Db, SurrealKv};
use surrealdb::opt::Config;
use surrealdb::opt::capabilities::Capabilities;
use surrealdb_types::{Action, RecordIdKey, Value as DbValue};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{
    CHANGE_BUFFER, Change, ChangeAction, ChangeStream, FoundryDb, FoundryDbError, Table, storable,
    validate_id,
};
use crate::factory::events::{reject_if_symlink, set_private_dir_mode, set_private_file_mode};

pub const SCHEMA: &str = include_str!("schema.surql");
const ENGINE_RELEASE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct SurrealKvDb {
    db: Surreal<Db>,
    engine_lock: PathBuf,
    lock: File,
}

fn backend(error: surrealdb::Error) -> FoundryDbError {
    FoundryDbError::Backend(error.to_string())
}

fn guard_symlink(path: &Path) -> Result<(), FoundryDbError> {
    reject_if_symlink(path).map_err(|_| FoundryDbError::Symlink(path.to_path_buf()))
}

/// The engine shuts down in the background after its handle is dropped and holds
/// its own lock until then.
async fn wait_for_engine_release(engine_lock: &Path) {
    let deadline = Instant::now() + ENGINE_RELEASE_TIMEOUT;
    while Instant::now() < deadline {
        let Ok(file) = OpenOptions::new().write(true).open(engine_lock) else {
            return;
        };
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(20)).await,
            _ => return,
        }
    }
}

const fn live_query(table: Table) -> &'static str {
    match table {
        Table::FactoryState => "LIVE SELECT * FROM factory_state",
        Table::Spec => "LIVE SELECT * FROM spec",
        Table::Sprint => "LIVE SELECT * FROM sprint",
        Table::Task => "LIVE SELECT * FROM task",
        Table::Question => "LIVE SELECT * FROM question",
        Table::AgentSlot => "LIVE SELECT * FROM agent_slot",
        Table::WorkerRun => "LIVE SELECT * FROM worker_run",
        Table::PullRequest => "LIVE SELECT * FROM pull_request",
        Table::KbQueryCache => "LIVE SELECT * FROM kb_query_cache",
        Table::AgentMessage => "LIVE SELECT * FROM agent_message",
        Table::AuditLog => "LIVE SELECT * FROM audit_log",
    }
}

fn split_row(row: DbValue) -> Option<(String, Value)> {
    let DbValue::Object(mut object) = row else {
        return None;
    };
    let DbValue::RecordId(record) = object.remove("id")? else {
        return None;
    };
    let RecordIdKey::String(id) = record.key else {
        return None;
    };
    Some((id, DbValue::Object(object).into_json_value()))
}

fn rows(value: DbValue) -> Vec<(String, Value)> {
    match value {
        DbValue::Array(items) => items.into_iter().filter_map(split_row).collect(),
        other => split_row(other).into_iter().collect(),
    }
}

impl SurrealKvDb {
    /// Opens `<factory_dir>/state.db` as its single writer.
    pub async fn open(factory_dir: &Path) -> Result<Self, FoundryDbError> {
        let state = factory_dir.join("state.db");
        let lock_path = factory_dir.join("state.db.lock");
        for path in [factory_dir, &state, &lock_path] {
            guard_symlink(path)?;
        }
        fs::create_dir_all(&state)?;
        for dir in [factory_dir, &state] {
            set_private_dir_mode(dir).map_err(|e| FoundryDbError::Backend(e.to_string()))?;
        }

        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        set_private_file_mode(&lock_path).map_err(|e| FoundryDbError::Backend(e.to_string()))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(FoundryDbError::DatabaseLocked(lock_path));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }

        let engine_lock = state.join("LOCK");
        wait_for_engine_release(&engine_lock).await;

        let config = Config::new().capabilities(Capabilities::new().with_all_net_targets_denied());
        let db = Surreal::new::<SurrealKv>((state.as_path(), config))
            .await
            .map_err(backend)?;
        db.use_ns("foundry").use_db("main").await.map_err(backend)?;
        db.query(SCHEMA)
            .await
            .and_then(|response| response.check())
            .map_err(backend)?;
        Ok(Self {
            db,
            engine_lock,
            lock,
        })
    }

    /// Returns once the engine has shut down and another writer may open the database.
    pub async fn close(self) {
        let Self {
            db,
            engine_lock,
            lock,
        } = self;
        drop(db);
        wait_for_engine_release(&engine_lock).await;
        drop(lock);
    }

    async fn select(
        &self,
        statement: &'static str,
        table: Table,
        id: Option<&str>,
    ) -> Result<Vec<(String, Value)>, FoundryDbError> {
        let mut query = self.db.query(statement).bind(("tb", table.name()));
        if let Some(id) = id {
            query = query.bind(("id", id.to_string()));
        }
        let mut response = query
            .await
            .and_then(|response| response.check())
            .map_err(backend)?;
        let value: DbValue = response.take(0).map_err(backend)?;
        Ok(rows(value))
    }
}

impl FoundryDb for SurrealKvDb {
    async fn upsert(&self, table: Table, id: &str, doc: Value) -> Result<(), FoundryDbError> {
        validate_id(id)?;
        self.db
            .query("UPSERT type::record($tb, $id) CONTENT $doc RETURN NONE")
            .bind(("tb", table.name()))
            .bind(("id", id.to_string()))
            .bind(("doc", storable(doc)?))
            .await
            .and_then(|response| response.check())
            .map_err(backend)?;
        Ok(())
    }

    async fn get(&self, table: Table, id: &str) -> Result<Option<Value>, FoundryDbError> {
        validate_id(id)?;
        let found = self
            .select("SELECT * FROM type::record($tb, $id)", table, Some(id))
            .await?;
        Ok(found.into_iter().next().map(|(_, doc)| doc))
    }

    async fn list(&self, table: Table) -> Result<Vec<(String, Value)>, FoundryDbError> {
        let mut found = self
            .select("SELECT * FROM type::table($tb)", table, None)
            .await?;
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found)
    }

    async fn delete(&self, table: Table, id: &str) -> Result<(), FoundryDbError> {
        validate_id(id)?;
        self.db
            .query("DELETE type::record($tb, $id)")
            .bind(("tb", table.name()))
            .bind(("id", id.to_string()))
            .await
            .and_then(|response| response.check())
            .map_err(backend)?;
        Ok(())
    }

    async fn watch(&self, tables: &[Table]) -> Result<ChangeStream, FoundryDbError> {
        let (sender, receiver) = mpsc::channel(CHANGE_BUFFER);
        let mut forwarders = JoinSet::new();
        for &table in tables {
            let mut response = self
                .db
                .query(live_query(table))
                .await
                .and_then(|response| response.check())
                .map_err(backend)?;
            let mut stream = response.stream::<DbValue>(0).map_err(backend)?;
            let sender = sender.clone();
            forwarders.spawn(async move {
                while let Some(Ok(notification)) = stream.next().await {
                    let action = match notification.action {
                        Action::Create => ChangeAction::Create,
                        Action::Update => ChangeAction::Update,
                        Action::Delete => ChangeAction::Delete,
                        _ => continue,
                    };
                    let Some((id, doc)) = split_row(notification.data) else {
                        continue;
                    };
                    let change = Change {
                        table,
                        id,
                        action,
                        doc,
                    };
                    if sender.send(change).await.is_err() {
                        break;
                    }
                }
            });
        }
        Ok(ChangeStream::new(receiver, forwarders))
    }
}
