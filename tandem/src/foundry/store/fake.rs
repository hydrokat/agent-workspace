use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{
    CHANGE_BUFFER, Change, ChangeAction, ChangeStream, FoundryDb, FoundryDbError, SumFilter, Table,
    Write, check_batch, storable, validate_field, validate_id,
};

#[derive(Default)]
pub struct FakeFoundryDb {
    records: Mutex<BTreeMap<(Table, String), Value>>,
    watchers: Mutex<Vec<(Vec<Table>, mpsc::Sender<Change>)>>,
    fail_apply: AtomicBool,
    fail_upsert: AtomicBool,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FakeFoundryDb {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the next `upsert` fail without writing anything.
    pub fn fail_next_upsert(&self) {
        self.fail_upsert.store(true, Ordering::SeqCst);
    }

    /// Makes the next `apply` fail without writing anything.
    pub fn fail_next_apply(&self) {
        self.fail_apply.store(true, Ordering::SeqCst);
    }

    async fn notify(&self, change: Change) {
        let targets: Vec<_> = {
            let mut watchers = locked(&self.watchers);
            watchers.retain(|(_, sender)| !sender.is_closed());
            watchers
                .iter()
                .filter(|(tables, _)| tables.contains(&change.table))
                .map(|(_, sender)| sender.clone())
                .collect()
        };
        for sender in targets {
            let _ = sender.send(change.clone()).await;
        }
    }
}

impl FoundryDb for FakeFoundryDb {
    async fn upsert(&self, table: Table, id: &str, doc: Value) -> Result<(), FoundryDbError> {
        if self.fail_upsert.swap(false, Ordering::SeqCst) {
            return Err(FoundryDbError::InvalidInput("injected failure".to_string()));
        }
        validate_id(id)?;
        let doc = storable(doc)?;
        let previous = locked(&self.records).insert((table, id.to_string()), doc.clone());
        let action = match previous {
            None => ChangeAction::Create,
            Some(old) if old == doc => return Ok(()),
            Some(_) => ChangeAction::Update,
        };
        self.notify(Change {
            table,
            id: id.to_string(),
            action,
            doc,
        })
        .await;
        Ok(())
    }

    async fn get(&self, table: Table, id: &str) -> Result<Option<Value>, FoundryDbError> {
        validate_id(id)?;
        Ok(locked(&self.records).get(&(table, id.to_string())).cloned())
    }

    async fn list(&self, table: Table) -> Result<Vec<(String, Value)>, FoundryDbError> {
        Ok(locked(&self.records)
            .iter()
            .filter(|((t, _), _)| *t == table)
            .map(|((_, id), doc)| (id.clone(), doc.clone()))
            .collect())
    }

    async fn delete(&self, table: Table, id: &str) -> Result<(), FoundryDbError> {
        validate_id(id)?;
        let removed = locked(&self.records).remove(&(table, id.to_string()));
        if let Some(doc) = removed {
            self.notify(Change {
                table,
                id: id.to_string(),
                action: ChangeAction::Delete,
                doc,
            })
            .await;
        }
        Ok(())
    }

    async fn apply(&self, writes: Vec<Write>) -> Result<(), FoundryDbError> {
        check_batch(&writes)?;
        if self.fail_apply.swap(false, Ordering::SeqCst) {
            return Err(FoundryDbError::InvalidInput("injected failure".to_string()));
        }
        let mut checked = Vec::with_capacity(writes.len());
        for write in writes {
            checked.push(match write {
                Write::Upsert { table, id, doc } => (table, id, Some(storable(doc)?)),
                Write::Delete { table, id } => (table, id, None),
            });
        }
        for (table, id, doc) in checked {
            match doc {
                Some(doc) => self.upsert(table, &id, doc).await?,
                None => self.delete(table, &id).await?,
            }
        }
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
        let records = locked(&self.records);
        let selected = records.iter().filter(|((t, _), doc)| {
            *t == table
                && filter.equals.as_ref().is_none_or(|(field, value)| {
                    doc.get(*field).and_then(Value::as_str) == Some(value)
                })
                && filter.since.as_ref().is_none_or(|(field, at)| {
                    doc.get(*field)
                        .and_then(Value::as_f64)
                        .is_some_and(|v| v >= *at)
                })
        });
        let mut totals = vec![0.0; fields.len()];
        for (_, doc) in selected {
            for (total, field) in totals.iter_mut().zip(fields) {
                *total += doc.get(*field).and_then(Value::as_f64).unwrap_or(0.0);
            }
        }
        Ok(totals)
    }

    async fn watch(&self, tables: &[Table]) -> Result<ChangeStream, FoundryDbError> {
        let (sender, receiver) = mpsc::channel(CHANGE_BUFFER);
        locked(&self.watchers).push((tables.to_vec(), sender));
        Ok(ChangeStream::new(receiver, JoinSet::new()))
    }
}
