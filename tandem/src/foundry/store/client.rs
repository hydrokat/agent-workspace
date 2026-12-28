//! `FoundryDb` client over the store service's local Unix socket (`RemoteDb`).

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::bootstrap::factory_root;
use super::service::{Request, StoreClient, WireCas, WireChange, WireSumFilter, WireWrite};
use super::{
    CHANGE_BUFFER, ChangeStream, FoundryDb, FoundryDbError, SearchHit, SearchQuery, SumFilter,
    Table, Write, check_batch, guard_symlink, private_dir, private_file, storable, validate_field,
    validate_id,
};

pub fn dashboard_lock_path(workspace: &Path) -> PathBuf {
    factory_root(workspace).join("dashboard.lock")
}

/// Ensures at most one dashboard runs per workspace without holding `state.db.lock`.
pub fn acquire_dashboard_lock(workspace: &Path) -> Result<File, FoundryDbError> {
    let factory_dir = factory_root(workspace);
    let lock_path = dashboard_lock_path(workspace);
    guard_symlink(&factory_dir)?;
    guard_symlink(&lock_path)?;
    private_dir(&factory_dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    private_file(&lock_path)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(FoundryDbError::DatabaseLocked(lock_path)),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

#[derive(Clone)]
pub struct RemoteDb {
    client: StoreClient,
}

impl RemoteDb {
    pub fn connect(workspace: &Path) -> Result<Self, FoundryDbError> {
        Ok(Self {
            client: StoreClient::connect(workspace)?,
        })
    }

    pub fn from_client(client: StoreClient) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &StoreClient {
        &self.client
    }
}

impl FoundryDb for RemoteDb {
    async fn upsert(&self, table: Table, id: &str, doc: Value) -> Result<(), FoundryDbError> {
        validate_id(id)?;
        let doc = storable(doc)?;
        let _ = self
            .client
            .call(&Request::DbUpsert {
                table: table.name().to_string(),
                id: id.to_string(),
                doc,
            })
            .await?;
        Ok(())
    }

    async fn get(&self, table: Table, id: &str) -> Result<Option<Value>, FoundryDbError> {
        validate_id(id)?;
        let value = self
            .client
            .call(&Request::DbGet {
                table: table.name().to_string(),
                id: id.to_string(),
            })
            .await?;
        if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(value))
        }
    }

    async fn list(&self, table: Table) -> Result<Vec<(String, Value)>, FoundryDbError> {
        let value = self
            .client
            .call(&Request::DbList {
                table: table.name().to_string(),
            })
            .await?;
        let Value::Array(items) = value else {
            return Err(FoundryDbError::Backend(
                "store service returned non-array for list".to_string(),
            ));
        };
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| FoundryDbError::Backend("list item missing id".to_string()))?
                .to_string();
            let doc = item.get("doc").cloned().unwrap_or(Value::Null);
            rows.push((id, doc));
        }
        Ok(rows)
    }

    async fn delete(&self, table: Table, id: &str) -> Result<(), FoundryDbError> {
        validate_id(id)?;
        let _ = self
            .client
            .call(&Request::DbDelete {
                table: table.name().to_string(),
                id: id.to_string(),
            })
            .await?;
        Ok(())
    }

    async fn apply(&self, writes: Vec<Write>) -> Result<(), FoundryDbError> {
        check_batch(&writes)?;
        if writes.is_empty() {
            return Ok(());
        }
        let wire: Vec<WireWrite> = writes.iter().map(WireWrite::from_write).collect();
        let _ = self
            .client
            .call(&Request::DbApply {
                writes: wire,
                checks: Vec::new(),
            })
            .await?;
        Ok(())
    }

    async fn apply_checked(
        &self,
        writes: Vec<Write>,
        checks: Vec<(Table, String, Option<u64>)>,
    ) -> Result<(), FoundryDbError> {
        check_batch(&writes)?;
        if writes.is_empty() {
            return Ok(());
        }
        let wire: Vec<WireWrite> = writes.iter().map(WireWrite::from_write).collect();
        let wire_checks: Vec<WireCas> = checks
            .into_iter()
            .map(|(table, id, expected_revision)| WireCas {
                table: table.name().to_string(),
                id,
                expected_revision,
            })
            .collect();
        let _ = self
            .client
            .call(&Request::DbApply {
                writes: wire,
                checks: wire_checks,
            })
            .await?;
        Ok(())
    }

    async fn sum(
        &self,
        table: Table,
        fields: &[&'static str],
        filter: &SumFilter,
    ) -> Result<Vec<f64>, FoundryDbError> {
        for field in fields
            .iter()
            .chain(filter.equals.iter().map(|(f, _)| f))
            .chain(filter.since.iter().map(|(f, _)| f))
        {
            validate_field(field)?;
        }
        let value = self
            .client
            .call(&Request::DbSum {
                table: table.name().to_string(),
                fields: fields.iter().map(|f| (*f).to_string()).collect(),
                filter: WireSumFilter {
                    equals: filter
                        .equals
                        .as_ref()
                        .map(|(k, v)| ((*k).to_string(), v.clone())),
                    since: filter.since.as_ref().map(|(k, v)| ((*k).to_string(), *v)),
                },
            })
            .await?;
        let totals: Vec<f64> = serde_json::from_value(value)?;
        Ok(totals)
    }

    async fn watch(&self, tables: &[Table]) -> Result<ChangeStream, FoundryDbError> {
        let stream = self.client.subscribe(tables).await?;
        let (sender, receiver) = mpsc::channel(CHANGE_BUFFER);
        let mut forwarders = JoinSet::new();
        forwarders.spawn(async move {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                            continue;
                        };
                        let Some(raw) = value.get("event").cloned() else {
                            continue;
                        };
                        let Ok(wire) = serde_json::from_value::<WireChange>(raw) else {
                            continue;
                        };
                        let Ok(change) = wire.into_change() else {
                            continue;
                        };
                        if sender.send(change).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(ChangeStream::new(receiver, forwarders))
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, FoundryDbError> {
        let value = self
            .client
            .call(&Request::DbSearch {
                query: query.clone(),
            })
            .await?;
        let hits: Vec<SearchHit> = serde_json::from_value(value)?;
        Ok(hits)
    }
}
