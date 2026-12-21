use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{
    CHANGE_BUFFER, Change, ChangeAction, ChangeStream, FoundryDb, FoundryDbError, Table, storable,
    validate_id,
};

#[derive(Default)]
pub struct FakeFoundryDb {
    records: Mutex<BTreeMap<(Table, String), Value>>,
    watchers: Mutex<Vec<(Vec<Table>, mpsc::Sender<Change>)>>,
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

    async fn watch(&self, tables: &[Table]) -> Result<ChangeStream, FoundryDbError> {
        let (sender, receiver) = mpsc::channel(CHANGE_BUFFER);
        locked(&self.watchers).push((tables.to_vec(), sender));
        Ok(ChangeStream::new(receiver, JoinSet::new()))
    }
}
