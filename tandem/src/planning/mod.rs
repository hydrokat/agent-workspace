//! Planning rules shared by the CLI, MCP server, and Foundry over a small
//! document-store trait backed by either the SurrealDB store or a workspace folder.

pub mod branches;
pub mod html;
pub mod import;
pub mod markdown;
pub mod specs;
pub mod sprints;
pub mod templates;
pub mod waves;

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::factory::store::write_atomic;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentError, DocumentStore, ExpectedRevision, validate_doc_id,
};
use crate::foundry::store::models::{Actor, DocumentKind, DocumentMediaType};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocOp {
    Put {
        id: String,
        kind: DocumentKind,
        media_type: DocumentMediaType,
        body: String,
    },
    Delete {
        id: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum PlanningError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub trait Documents: Send + Sync {
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<String>, PlanningError>> + Send;
    fn list_prefix(
        &self,
        prefix: &str,
    ) -> impl Future<Output = Result<Vec<(String, String)>, PlanningError>> + Send;
    fn apply(&self, ops: Vec<DocOp>) -> impl Future<Output = Result<(), PlanningError>> + Send;
}

/// Reads and writes workspace folders directly (used by importer and parity tests).
pub struct FolderDocuments {
    root: PathBuf,
}

impl FolderDocuments {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn walk(&self, dir: &Path, out: &mut Vec<(String, String)>) -> Result<(), PlanningError> {
        if !dir.is_dir() {
            return Ok(());
        }
        let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                self.walk(&path, out)?;
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(&self.root)
                    .map_err(|_| PlanningError::Invalid("path escaped root".to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                if let Ok(body) = fs::read_to_string(&path) {
                    out.push((rel, body));
                }
            }
        }
        Ok(())
    }
}

impl Documents for FolderDocuments {
    async fn get(&self, id: &str) -> Result<Option<String>, PlanningError> {
        validate_doc_id(id)?;
        let path = self.root.join(id);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                Ok(Some(fs::read_to_string(path)?))
            }
            Ok(_) => Err(PlanningError::Invalid(format!(
                "refusing non-regular file {id:?}"
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, PlanningError> {
        let mut all = Vec::new();
        let top = prefix.trim_end_matches('/');
        if top.is_empty() {
            for folder in ["specs", "sprints", "knowledgebase"] {
                self.walk(&self.root.join(folder), &mut all)?;
            }
        } else {
            let first = top.split('/').next().unwrap_or(top);
            self.walk(&self.root.join(first), &mut all)?;
        }
        all.retain(|(id, _)| prefix.is_empty() || id.starts_with(prefix));
        all.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(all)
    }

    async fn apply(&self, ops: Vec<DocOp>) -> Result<(), PlanningError> {
        for op in ops {
            match op {
                DocOp::Put { id, body, .. } => {
                    validate_doc_id(&id)?;
                    let path = self.root.join(&id);
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    write_atomic(&path, body.as_bytes())
                        .map_err(|e| PlanningError::Invalid(e.to_string()))?;
                }
                DocOp::Delete { id } => {
                    validate_doc_id(&id)?;
                    let path = self.root.join(&id);
                    match fs::remove_file(&path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        }
        Ok(())
    }
}

/// Adapts the SurrealDB `DocumentStore` to the `Documents` trait.
pub struct StoreDocuments<D: FoundryDb> {
    store: DocumentStore<D>,
    actor: Actor,
}

impl<D: FoundryDb> StoreDocuments<D> {
    pub fn new(store: DocumentStore<D>, actor: Actor) -> Self {
        Self { store, actor }
    }

    pub fn store(&self) -> &DocumentStore<D> {
        &self.store
    }
}

impl<D: FoundryDb> Documents for StoreDocuments<D> {
    async fn get(&self, id: &str) -> Result<Option<String>, PlanningError> {
        Ok(self.store.get(id).await?.map(|doc| doc.body))
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, PlanningError> {
        let docs = self.store.list_prefix(prefix, false).await?;
        Ok(docs.into_iter().map(|d| (d.id, d.body)).collect())
    }

    async fn apply(&self, ops: Vec<DocOp>) -> Result<(), PlanningError> {
        let mut puts = Vec::new();
        let mut deletes = Vec::new();
        for op in ops {
            match op {
                DocOp::Put {
                    id,
                    kind,
                    media_type,
                    body,
                } => puts.push(DocWriteOp {
                    id,
                    kind,
                    media_type,
                    body,
                    meta: json!({}),
                    expected: ExpectedRevision::Any,
                }),
                DocOp::Delete { id } => deletes.push(id),
            }
        }
        if !puts.is_empty() {
            self.store.batch(puts, self.actor.clone()).await?;
        }
        for id in deletes {
            let _ = self
                .store
                .delete(&id, ExpectedRevision::Any, self.actor.clone())
                .await?;
        }
        Ok(())
    }
}

pub fn group_by_dir(
    entries: Vec<(String, String)>,
    root: &str,
) -> BTreeMap<String, BTreeMap<String, String>> {
    let prefix = format!("{root}/");
    let mut dirs: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (id, body) in entries {
        let Some(rest) = id.strip_prefix(&prefix) else {
            continue;
        };
        let Some((dir, file)) = rest.split_once('/') else {
            continue;
        };
        if !file.contains('/') {
            dirs.entry(dir.to_string())
                .or_default()
                .insert(file.to_string(), body);
        }
    }
    dirs
}
