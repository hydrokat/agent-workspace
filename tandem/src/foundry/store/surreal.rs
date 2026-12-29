//! The only file that may use the database crate (`tests/tos_guard.rs`).

use std::fs::{File, OpenOptions, TryLockError};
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

use super::SCHEMA;
use super::{
    CHANGE_BUFFER, Change, ChangeAction, ChangeStream, FoundryDb, FoundryDbError, MAX_QUERY_BYTES,
    MAX_SEARCH_LIMIT, SearchHit, SearchQuery, SumFilter, Table, Write, check_batch, guard_symlink,
    private_dir, private_file, storable, validate_field, validate_id,
};

const ENGINE_RELEASE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct SurrealKvDb {
    db: Surreal<Db>,
    engine_lock: PathBuf,
    lock: File,
}

fn backend(error: surrealdb::Error) -> FoundryDbError {
    FoundryDbError::Backend(error.to_string())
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
        Table::SchemaVersion => "LIVE SELECT * FROM schema_version",
        Table::TokenLedger => "LIVE SELECT * FROM token_ledger",
        Table::ReviewCycle => "LIVE SELECT * FROM review_cycle",
        Table::DeployRun => "LIVE SELECT * FROM deploy_run",
        Table::Idea => "LIVE SELECT * FROM idea",
        Table::Document => "LIVE SELECT * FROM document",
        Table::DocumentRevision => "LIVE SELECT * FROM document_revision",
        Table::WorkspaceMeta => "LIVE SELECT * FROM workspace_meta",
        Table::KbChunk => "LIVE SELECT * FROM kb_chunk",
        Table::DocLink => "LIVE SELECT * FROM doc_link",
        Table::Repo => "LIVE SELECT * FROM repo",
        Table::FoundryTuiState => "LIVE SELECT * FROM foundry_tui_state",
        Table::Staffing => "LIVE SELECT * FROM staffing",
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
        private_dir(factory_dir)?;
        private_dir(&state)?;

        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        private_file(&lock_path)?;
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
        let opened = Self {
            db,
            engine_lock,
            lock,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        if let Err(error) = super::migrate::upgrade_schema(&opened, now).await {
            opened.close().await;
            return Err(error);
        }
        Ok(opened)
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

    async fn apply(&self, writes: Vec<Write>) -> Result<(), FoundryDbError> {
        check_batch(&writes)?;
        if writes.is_empty() {
            return Ok(());
        }
        let mut sql = String::from("BEGIN TRANSACTION;\n");
        for (i, write) in writes.iter().enumerate() {
            sql.push_str(&match write {
                Write::Upsert { .. } => {
                    format!("UPSERT type::record($tb{i}, $id{i}) CONTENT $doc{i} RETURN NONE;\n")
                }
                Write::Delete { .. } => format!("DELETE type::record($tb{i}, $id{i});\n"),
            });
        }
        sql.push_str("COMMIT TRANSACTION;");
        let mut query = self.db.query(sql);
        for (i, write) in writes.into_iter().enumerate() {
            let (table, id) = match &write {
                Write::Upsert { table, id, .. } | Write::Delete { table, id } => {
                    (*table, id.clone())
                }
            };
            query = query
                .bind((format!("tb{i}"), table.name()))
                .bind((format!("id{i}"), id));
            if let Write::Upsert { doc, .. } = write {
                query = query.bind((format!("doc{i}"), storable(doc)?));
            }
        }
        query
            .await
            .and_then(|response| response.check())
            .map_err(backend)?;
        Ok(())
    }

    async fn sum(
        &self,
        table: Table,
        fields: &[&'static str],
        filter: &SumFilter,
    ) -> Result<Vec<f64>, FoundryDbError> {
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let mut columns = Vec::with_capacity(fields.len());
        for (i, field) in fields.iter().enumerate() {
            validate_field(field)?;
            columns.push(format!("math::sum({field} ?? 0) AS s{i}"));
        }
        let mut conditions = Vec::new();
        if let Some((field, _)) = &filter.equals {
            validate_field(field)?;
            conditions.push(format!("{field} = $equals"));
        }
        if let Some((field, _)) = &filter.since {
            validate_field(field)?;
            conditions.push(format!("{field} >= $since"));
        }
        let mut sql = format!("SELECT {} FROM type::table($tb)", columns.join(", "));
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" GROUP ALL");
        let mut query = self.db.query(sql).bind(("tb", table.name()));
        if let Some((_, value)) = &filter.equals {
            query = query.bind(("equals", value.clone()));
        }
        if let Some((_, since)) = filter.since {
            query = query.bind(("since", since));
        }
        let mut response = query
            .await
            .and_then(|response| response.check())
            .map_err(backend)?;
        let value: DbValue = response.take(0).map_err(backend)?;
        let row = match value.into_json_value() {
            Value::Array(mut rows) if !rows.is_empty() => rows.swap_remove(0),
            Value::Object(row) => Value::Object(row),
            _ => Value::Null,
        };
        Ok((0..fields.len())
            .map(|i| {
                row.get(format!("s{i}"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
            })
            .collect())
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
                while let Some(item) = stream.next().await {
                    let Ok(notification) = item else {
                        continue;
                    };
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

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, FoundryDbError> {
        let q = query.query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let q: String = q.chars().take(MAX_QUERY_BYTES).collect();
        let limit = query.limit.clamp(1, MAX_SEARCH_LIMIT);

        // SurrealDB 4.1.0 requires projecting arithmetic score expressions as an alias before ORDER BY.
        let sql = "SELECT id, document, kind, title, heading_path, start_line, end_line, \
                   (search::score(1) * 3 + search::score(2) * 2 + search::score(3)) AS score, \
                   search::highlight('<b>', '</b>', 3) AS snippet \
                   FROM kb_chunk \
                   WHERE title @1@ $q OR heading_path @2@ $q OR body @3@ $q \
                   ORDER BY score DESC LIMIT $limit";
        let mut resp = self
            .db
            .query(sql)
            .bind(("q", q))
            .bind(("limit", (limit * 4) as i64))
            .await
            .and_then(|r| r.check())
            .map_err(backend)?;
        let raw: DbValue = resp.take(0).map_err(backend)?;
        let mut hits = Vec::new();
        for (id, obj) in rows(raw) {
            let document = obj
                .get("document")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let kind = obj
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !query.kinds.is_empty() && !query.kinds.iter().any(|k| k == &kind) {
                continue;
            }
            if let Some(ref prefix) = query.prefix
                && !document.starts_with(prefix)
            {
                continue;
            }
            hits.push(SearchHit {
                id,
                document,
                kind,
                title: obj
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                heading_path: obj
                    .get("heading_path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                start_line: obj.get("start_line").and_then(Value::as_u64).unwrap_or(1) as usize,
                end_line: obj.get("end_line").and_then(Value::as_u64).unwrap_or(1) as usize,
                snippet: obj
                    .get("snippet")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                score: obj.get("score").and_then(Value::as_f64).unwrap_or(0.0),
            });
            if hits.len() >= limit {
                break;
            }
        }
        Ok(hits)
    }
}
