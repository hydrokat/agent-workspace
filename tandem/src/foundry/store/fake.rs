use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{
    CHANGE_BUFFER, CONFLICT, Change, ChangeAction, ChangeStream, FoundryDb, FoundryDbError,
    MAX_DOCUMENT_BYTES, MAX_QUERY_BYTES, MAX_SEARCH_LIMIT, SearchHit, SearchQuery, SumFilter,
    Table, Write, check_batch, storable, validate_field, validate_id,
};

const DOCUMENT_KINDS: &[&str] = &[
    "spec_impl",
    "spec_task",
    "spec_index",
    "sprint",
    "sprint_doc",
    "kb_note",
    "kb_index",
    "other",
];
const MEDIA_TYPES: &[&str] = &[
    "text/markdown",
    "text/html",
    "text/plain",
    "application/json",
];
const AUTHORITIES: &[&str] = &["files", "store"];

fn check_enum(doc: &Value, field: &str, allowed: &[&str]) -> Result<(), FoundryDbError> {
    match doc.get(field).and_then(Value::as_str) {
        Some(value) if allowed.contains(&value) => Ok(()),
        other => Err(FoundryDbError::Backend(format!(
            "invalid {field} {other:?}"
        ))),
    }
}

fn check_body_and_hash(doc: &Value) -> Result<(), FoundryDbError> {
    let body = doc
        .get("body")
        .and_then(Value::as_str)
        .ok_or_else(|| FoundryDbError::Backend("missing string body".to_string()))?;
    if body.len() > MAX_DOCUMENT_BYTES {
        return Err(FoundryDbError::Backend(format!(
            "body exceeds {MAX_DOCUMENT_BYTES} bytes"
        )));
    }
    let hash = doc
        .get("content_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| FoundryDbError::Backend("missing string content_hash".to_string()))?;
    if hash.len() != 64 {
        return Err(FoundryDbError::Backend(
            "content_hash must be 64 bytes".to_string(),
        ));
    }
    if doc.get("revision").and_then(Value::as_i64).unwrap_or(0) < 1 {
        return Err(FoundryDbError::Backend(
            "revision must be at least 1".to_string(),
        ));
    }
    Ok(())
}

fn validate_schema_contract(table: Table, doc: &Value) -> Result<(), FoundryDbError> {
    match table {
        Table::Document => {
            check_enum(doc, "kind", DOCUMENT_KINDS)?;
            check_enum(doc, "media_type", MEDIA_TYPES)?;
            check_body_and_hash(doc)?;
            if !doc.get("meta").is_some_and(Value::is_object) {
                return Err(FoundryDbError::Backend(
                    "document meta must be an object".to_string(),
                ));
            }
            if !doc.get("updated_by").is_some_and(Value::is_object) {
                return Err(FoundryDbError::Backend(
                    "document updated_by must be an object".to_string(),
                ));
            }
            if !doc.get("updated_at").is_some_and(Value::is_number) {
                return Err(FoundryDbError::Backend(
                    "document updated_at must be a number".to_string(),
                ));
            }
        }
        Table::DocumentRevision => {
            if !doc.get("document").is_some_and(Value::is_string) {
                return Err(FoundryDbError::Backend(
                    "document_revision.document must be a string".to_string(),
                ));
            }
            check_body_and_hash(doc)?;
            if !doc.get("actor").is_some_and(Value::is_object) {
                return Err(FoundryDbError::Backend(
                    "document_revision.actor must be an object".to_string(),
                ));
            }
            if !doc.get("at").is_some_and(Value::is_number) {
                return Err(FoundryDbError::Backend(
                    "document_revision.at must be a number".to_string(),
                ));
            }
        }
        Table::WorkspaceMeta => {
            check_enum(doc, "authority", AUTHORITIES)?;
            if !doc.get("workspace_id").is_some_and(Value::is_string) {
                return Err(FoundryDbError::Backend(
                    "workspace_meta.workspace_id must be a string".to_string(),
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Default)]
pub struct FakeFoundryDb {
    records: Mutex<BTreeMap<(Table, String), Value>>,
    watchers: Mutex<Vec<(Vec<Table>, mpsc::Sender<Change>)>>,
    fail_apply: AtomicBool,
    fail_upsert: AtomicBool,
    checking: tokio::sync::Mutex<()>,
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

    /// Makes the next batch fail without writing anything. Roster changes are spared,
    /// as a running supervisor makes them at any moment.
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
        validate_schema_contract(table, &doc)?;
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
        let staffing = writes
            .iter()
            .any(|write| matches!(write, Write::Upsert { table, .. } if *table == Table::Staffing));
        if !staffing && self.fail_apply.swap(false, Ordering::SeqCst) {
            return Err(FoundryDbError::InvalidInput("injected failure".to_string()));
        }
        let mut checked = Vec::with_capacity(writes.len());
        for write in writes {
            checked.push(match write {
                Write::Upsert { table, id, doc } => {
                    let doc = storable(doc)?;
                    validate_schema_contract(table, &doc)?;
                    (table, id, Some(doc))
                }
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

    async fn apply_checked(
        &self,
        writes: Vec<Write>,
        checks: Vec<(Table, String, Option<u64>)>,
    ) -> Result<(), FoundryDbError> {
        let _checking = self.checking.lock().await;
        for (table, id, expected) in checks {
            let current = self
                .get(table, &id)
                .await?
                .and_then(|doc| doc.get("revision").and_then(Value::as_u64));
            if current != expected {
                return Err(FoundryDbError::Backend(format!(
                    "document {id:?} {CONFLICT} {expected:?}, current revision is {current:?}"
                )));
            }
        }
        self.apply(writes).await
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

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, FoundryDbError> {
        let trimmed: String = query.query.trim().chars().take(MAX_QUERY_BYTES).collect();
        const STOPWORDS: &[&str] = &[
            "the", "and", "for", "with", "from", "that", "this", "what", "when", "where", "which",
            "who", "why", "how", "does", "are", "can", "may", "not", "but", "into", "any", "all",
            "on", "in", "to", "of", "by", "is", "it", "an", "as", "at", "or", "be", "do",
        ];
        let terms: Vec<String> = trimmed
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 2)
            .map(|w| w.to_ascii_lowercase())
            .filter(|w| !STOPWORDS.contains(&w.as_str()))
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let limit = query.limit.clamp(1, MAX_SEARCH_LIMIT);
        let records = locked(&self.records);
        let mut hits = Vec::new();
        for ((table, id), doc) in records.iter() {
            if *table != Table::KbChunk {
                continue;
            }
            let document = doc.get("document").and_then(Value::as_str).unwrap_or("");
            let kind = doc.get("kind").and_then(Value::as_str).unwrap_or("");
            if !query.kinds.is_empty() && !query.kinds.iter().any(|k| k == kind) {
                continue;
            }
            if let Some(ref prefix) = query.prefix
                && !document.starts_with(prefix)
            {
                continue;
            }
            let title = doc.get("title").and_then(Value::as_str).unwrap_or("");
            let heading_path = doc
                .get("heading_path")
                .and_then(Value::as_str)
                .unwrap_or("");
            let body = doc.get("body").and_then(Value::as_str).unwrap_or("");
            let tl = title.to_ascii_lowercase();
            let hl = heading_path.to_ascii_lowercase();
            let bl = body.to_ascii_lowercase();
            let mut score = 0.0f64;
            for term in &terms {
                let stem = term
                    .trim_end_matches('s')
                    .trim_end_matches("ing")
                    .trim_end_matches("ed");
                let needle = if stem.len() >= 3 { stem } else { term.as_str() };
                if tl.contains(needle) {
                    score += 3.0;
                }
                if hl.contains(needle) {
                    score += 2.0;
                }
                if bl.contains(needle) {
                    score += 1.0;
                }
            }
            if score > 0.0 {
                let snippet: String = body.chars().take(240).collect();
                hits.push(SearchHit {
                    id: id.clone(),
                    document: document.to_string(),
                    kind: kind.to_string(),
                    title: title.to_string(),
                    heading_path: heading_path.to_string(),
                    start_line: doc.get("start_line").and_then(Value::as_u64).unwrap_or(1) as usize,
                    end_line: doc.get("end_line").and_then(Value::as_u64).unwrap_or(1) as usize,
                    snippet,
                    score,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.document.cmp(&b.document))
        });
        hits.truncate(limit);
        Ok(hits)
    }
}
