//! Document repository: compare-and-swap writes, immutable revisions, and atomic batches.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::models::{
    Actor, DocumentKind, DocumentMediaType, DocumentRecord, DocumentRevisionRecord, Record,
};
use super::repo::{Repo, sha256_hex};
use super::{FoundryDb, FoundryDbError, MAX_DOCUMENT_BYTES, MAX_RECORD_ID_BYTES, Table, Write};
use crate::factory::redact::{RedactContext, redact};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    pub line: usize,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "revision", rename_all = "snake_case")]
pub enum ExpectedRevision {
    Any,
    New,
    CreateOnly,
    Exact(u64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocWriteOp {
    pub id: String,
    pub kind: DocumentKind,
    pub media_type: DocumentMediaType,
    pub body: String,
    pub meta: Value,
    pub expected: ExpectedRevision,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WriteOutcome {
    pub record: DocumentRecord,
    pub secret_findings: Vec<SecretFinding>,
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error("invalid document id {id:?}: {reason}")]
    InvalidId { id: String, reason: &'static str },
    #[error("document body for {id:?} exceeds {MAX_DOCUMENT_BYTES} bytes")]
    TooLarge { id: String },
    #[error("document {id:?} conflict: expected {expected:?}, current revision is {current:?}")]
    Conflict {
        id: String,
        expected: ExpectedRevision,
        current: Option<u64>,
    },
    #[error("document {0:?} not found")]
    NotFound(String),
    #[error("revision {revision} not found for document {id:?}")]
    RevisionNotFound { id: String, revision: u64 },
    #[error("duplicate document id {0:?} in batch")]
    DuplicateInBatch(String),
    #[error("document meta for {0:?} must be a JSON object")]
    InvalidMeta(String),
    #[error(transparent)]
    Db(#[from] FoundryDbError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub fn validate_doc_id(id: &str) -> Result<(), DocumentError> {
    let invalid = |reason: &'static str| DocumentError::InvalidId {
        id: id.to_string(),
        reason,
    };
    if id.is_empty() {
        return Err(invalid("must not be empty"));
    }
    if id.len() > MAX_RECORD_ID_BYTES {
        return Err(invalid("exceeds 256 bytes"));
    }
    if id.starts_with('/') || id.ends_with('/') {
        return Err(invalid(
            "must be relative without leading or trailing slash",
        ));
    }
    if id.contains('\\') {
        return Err(invalid("must not contain backslashes"));
    }
    if id.contains(':') {
        return Err(invalid("must not contain colons"));
    }
    if id.chars().any(char::is_control) {
        return Err(invalid("must not contain control characters"));
    }
    for segment in id.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(invalid("contains empty or traversal path segment"));
        }
    }
    Ok(())
}

pub fn revision_record_id(doc_id: &str, revision: u64) -> String {
    sha256_hex(format!("{doc_id}@{revision}").as_bytes())
}

pub fn scan_secrets(body: &str, context: &RedactContext) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    for (idx, line) in body.split('\n').enumerate() {
        let stripped = line.strip_suffix('\r').unwrap_or(line);
        let count = redact(stripped, context).replacements();
        if count > 0 {
            findings.push(SecretFinding {
                line: idx + 1,
                count,
            });
        }
    }
    findings
}

fn check_expected(
    id: &str,
    expected: ExpectedRevision,
    current: Option<&DocumentRecord>,
) -> Result<(), DocumentError> {
    let current_rev = current.map(|d| d.revision);
    let ok = match expected {
        ExpectedRevision::Any => true,
        ExpectedRevision::New => current.is_none_or(|d| d.deleted),
        ExpectedRevision::CreateOnly => current.is_none(),
        ExpectedRevision::Exact(rev) => current_rev == Some(rev),
    };
    if ok {
        return Ok(());
    }
    Err(DocumentError::Conflict {
        id: id.to_string(),
        expected,
        current: current_rev,
    })
}

fn make_writes(
    record: &DocumentRecord,
    actor: &Actor,
    at: f64,
) -> Result<[Write; 2], DocumentError> {
    record.validate()?;
    let rev = DocumentRevisionRecord {
        id: revision_record_id(&record.id, record.revision),
        document: record.id.clone(),
        revision: record.revision,
        body: record.body.clone(),
        content_hash: record.content_hash.clone(),
        deleted: record.deleted,
        actor: actor.clone(),
        at,
    };
    rev.validate()?;
    Ok([
        Write::Upsert {
            table: Table::Document,
            id: record.id.clone(),
            doc: serde_json::to_value(record)?,
        },
        Write::Upsert {
            table: Table::DocumentRevision,
            id: rev.id.clone(),
            doc: serde_json::to_value(&rev)?,
        },
    ])
}

pub fn line_diff(from_body: &str, to_body: &str) -> String {
    let from_lines: Vec<&str> = from_body.lines().collect();
    let to_lines: Vec<&str> = to_body.lines().collect();
    let mut out = String::new();
    let max_len = from_lines.len().max(to_lines.len());
    for i in 0..max_len {
        match (from_lines.get(i), to_lines.get(i)) {
            (Some(a), Some(b)) if a == b => {
                out.push(' ');
                out.push_str(a);
                out.push('\n');
            }
            (a, b) => {
                if let Some(a) = a {
                    out.push('-');
                    out.push_str(a);
                    out.push('\n');
                }
                if let Some(b) = b {
                    out.push('+');
                    out.push_str(b);
                    out.push('\n');
                }
            }
        }
    }
    out
}

pub struct DocumentStore<D: FoundryDb> {
    repo: Repo<D>,
    redaction: Arc<RedactContext>,
}

impl<D: FoundryDb> Clone for DocumentStore<D> {
    fn clone(&self) -> Self {
        Self {
            repo: self.repo.clone(),
            redaction: self.redaction.clone(),
        }
    }
}

impl<D: FoundryDb> DocumentStore<D> {
    pub fn new(repo: Repo<D>) -> Self {
        Self {
            repo,
            redaction: Arc::new(RedactContext::from_env()),
        }
    }

    pub fn with_redaction(mut self, redaction: RedactContext) -> Self {
        self.redaction = Arc::new(redaction);
        self
    }

    pub fn repo(&self) -> &Repo<D> {
        &self.repo
    }

    pub async fn get(&self, id: &str) -> Result<Option<DocumentRecord>, DocumentError> {
        validate_doc_id(id)?;
        Ok(self
            .repo
            .get::<DocumentRecord>(id)
            .await?
            .filter(|doc| !doc.deleted))
    }

    pub async fn get_including_deleted(
        &self,
        id: &str,
    ) -> Result<Option<DocumentRecord>, DocumentError> {
        validate_doc_id(id)?;
        Ok(self.repo.get::<DocumentRecord>(id).await?)
    }

    pub async fn list_prefix(
        &self,
        prefix: &str,
        include_deleted: bool,
    ) -> Result<Vec<DocumentRecord>, DocumentError> {
        let mut docs = self.repo.list::<DocumentRecord>().await?;
        docs.retain(|doc| {
            (include_deleted || !doc.deleted) && (prefix.is_empty() || doc.id.starts_with(prefix))
        });
        docs.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(docs)
    }

    pub async fn put(&self, op: DocWriteOp, actor: Actor) -> Result<WriteOutcome, DocumentError> {
        let mut outcomes = self.batch(vec![op], actor).await?;
        Ok(outcomes.remove(0))
    }

    pub async fn batch(
        &self,
        ops: Vec<DocWriteOp>,
        actor: Actor,
    ) -> Result<Vec<WriteOutcome>, DocumentError> {
        if ops.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen = BTreeSet::new();
        for op in &ops {
            validate_doc_id(&op.id)?;
            if op.body.len() > MAX_DOCUMENT_BYTES {
                return Err(DocumentError::TooLarge { id: op.id.clone() });
            }
            if !op.meta.is_object() {
                return Err(DocumentError::InvalidMeta(op.id.clone()));
            }
            if !seen.insert(op.id.as_str()) {
                return Err(DocumentError::DuplicateInBatch(op.id.clone()));
            }
        }

        let _guard = self.repo.write_guard().await;
        let at = self.repo.now();
        let mut writes = Vec::with_capacity(ops.len() * 2);
        let mut checks = Vec::with_capacity(ops.len());
        let mut outcomes = Vec::with_capacity(ops.len());

        for op in ops {
            let current = self.repo.get::<DocumentRecord>(&op.id).await?;
            check_expected(&op.id, op.expected, current.as_ref())?;
            if !matches!(op.expected, ExpectedRevision::Any) {
                checks.push((
                    Table::Document,
                    op.id.clone(),
                    current.as_ref().map(|d| d.revision),
                ));
            }
            let next_rev = current.as_ref().map_or(1, |d| d.revision + 1);
            let secret_findings = scan_secrets(&op.body, &self.redaction);
            let record = DocumentRecord {
                id: op.id,
                kind: op.kind,
                content_hash: sha256_hex(op.body.as_bytes()),
                body: op.body,
                media_type: op.media_type,
                revision: next_rev,
                deleted: false,
                meta: op.meta,
                updated_by: actor.clone(),
                updated_at: at,
            };
            let pair = make_writes(&record, &actor, at)?;
            writes.extend(pair);
            outcomes.push(WriteOutcome {
                record,
                secret_findings,
            });
        }

        self.repo.db().apply_checked(writes, checks).await?;
        Ok(outcomes)
    }

    pub async fn delete(
        &self,
        id: &str,
        expected: ExpectedRevision,
        actor: Actor,
    ) -> Result<DocumentRecord, DocumentError> {
        validate_doc_id(id)?;
        let _guard = self.repo.write_guard().await;
        let current = self
            .repo
            .get::<DocumentRecord>(id)
            .await?
            .ok_or_else(|| DocumentError::NotFound(id.to_string()))?;
        if current.deleted {
            return Err(DocumentError::NotFound(id.to_string()));
        }
        check_expected(id, expected, Some(&current))?;
        let at = self.repo.now();
        let tombstone = DocumentRecord {
            revision: current.revision + 1,
            deleted: true,
            updated_by: actor.clone(),
            updated_at: at,
            ..current
        };
        let writes = make_writes(&tombstone, &actor, at)?;
        self.repo
            .db()
            .apply_checked(
                writes.to_vec(),
                vec![(Table::Document, id.to_string(), Some(current.revision))],
            )
            .await?;
        Ok(tombstone)
    }

    pub async fn move_doc(
        &self,
        from: &str,
        to: &str,
        expected_from: ExpectedRevision,
        expected_to: ExpectedRevision,
        actor: Actor,
    ) -> Result<WriteOutcome, DocumentError> {
        validate_doc_id(from)?;
        validate_doc_id(to)?;
        if from == to {
            return Err(DocumentError::DuplicateInBatch(to.to_string()));
        }
        let _guard = self.repo.write_guard().await;
        let source = self
            .repo
            .get::<DocumentRecord>(from)
            .await?
            .filter(|d| !d.deleted)
            .ok_or_else(|| DocumentError::NotFound(from.to_string()))?;
        check_expected(from, expected_from, Some(&source))?;
        let dest_current = self.repo.get::<DocumentRecord>(to).await?;
        check_expected(to, expected_to, dest_current.as_ref())?;

        let at = self.repo.now();
        let secret_findings = scan_secrets(&source.body, &self.redaction);
        let tombstone = DocumentRecord {
            revision: source.revision + 1,
            deleted: true,
            updated_by: actor.clone(),
            updated_at: at,
            ..source.clone()
        };
        let moved = DocumentRecord {
            id: to.to_string(),
            kind: source.kind,
            body: source.body,
            media_type: source.media_type,
            content_hash: source.content_hash,
            revision: dest_current.as_ref().map_or(1, |d| d.revision + 1),
            deleted: false,
            meta: source.meta,
            updated_by: actor.clone(),
            updated_at: at,
        };
        let mut writes = Vec::with_capacity(4);
        writes.extend(make_writes(&tombstone, &actor, at)?);
        writes.extend(make_writes(&moved, &actor, at)?);
        self.repo
            .db()
            .apply_checked(
                writes,
                vec![
                    (Table::Document, from.to_string(), Some(source.revision)),
                    (
                        Table::Document,
                        to.to_string(),
                        dest_current.as_ref().map(|d| d.revision),
                    ),
                ],
            )
            .await?;
        Ok(WriteOutcome {
            record: moved,
            secret_findings,
        })
    }

    pub async fn history(&self, id: &str) -> Result<Vec<DocumentRevisionRecord>, DocumentError> {
        validate_doc_id(id)?;
        let mut revs = self.repo.list::<DocumentRevisionRecord>().await?;
        revs.retain(|rev| rev.document == id);
        revs.sort_by_key(|rev| rev.revision);
        Ok(revs)
    }

    pub async fn diff(
        &self,
        id: &str,
        from_rev: u64,
        to_rev: u64,
    ) -> Result<String, DocumentError> {
        let revs = self.history(id).await?;
        let from = revs
            .iter()
            .find(|r| r.revision == from_rev)
            .ok_or_else(|| DocumentError::RevisionNotFound {
                id: id.to_string(),
                revision: from_rev,
            })?;
        let to = revs.iter().find(|r| r.revision == to_rev).ok_or_else(|| {
            DocumentError::RevisionNotFound {
                id: id.to_string(),
                revision: to_rev,
            }
        })?;
        Ok(line_diff(&from.body, &to.body))
    }

    pub async fn revert(
        &self,
        id: &str,
        target_rev: u64,
        expected: ExpectedRevision,
        actor: Actor,
    ) -> Result<WriteOutcome, DocumentError> {
        validate_doc_id(id)?;
        let _guard = self.repo.write_guard().await;
        let current = self
            .repo
            .get::<DocumentRecord>(id)
            .await?
            .ok_or_else(|| DocumentError::NotFound(id.to_string()))?;
        check_expected(id, expected, Some(&current))?;
        let target = self
            .repo
            .get::<DocumentRevisionRecord>(&revision_record_id(id, target_rev))
            .await?
            .ok_or_else(|| DocumentError::RevisionNotFound {
                id: id.to_string(),
                revision: target_rev,
            })?;
        let at = self.repo.now();
        let secret_findings = scan_secrets(&target.body, &self.redaction);
        let restored = DocumentRecord {
            id: id.to_string(),
            kind: current.kind,
            body: target.body,
            media_type: current.media_type,
            content_hash: target.content_hash,
            revision: current.revision + 1,
            deleted: false,
            meta: if current.meta.is_object() {
                current.meta
            } else {
                json!({})
            },
            updated_by: actor.clone(),
            updated_at: at,
        };
        let writes = make_writes(&restored, &actor, at)?;
        self.repo
            .db()
            .apply_checked(
                writes.to_vec(),
                vec![(Table::Document, id.to_string(), Some(current.revision))],
            )
            .await?;
        Ok(WriteOutcome {
            record: restored,
            secret_findings,
        })
    }
}
