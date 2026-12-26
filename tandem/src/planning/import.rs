//! Importer from `specs/`, `sprints/`, and `knowledgebase/` into the workspace store
//! with dry-run reporting and byte-for-byte export proof.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::factory::redact::RedactContext;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::MAX_DOCUMENT_BYTES;
use crate::foundry::store::backup::export_documents;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentStore, ExpectedRevision, SecretFinding, scan_secrets, validate_doc_id,
};
use crate::foundry::store::models::{Actor, DocumentKind, DocumentMediaType};
use crate::foundry::store::repo::sha256_hex;

pub const IMPORT_ROOTS: &[&str] = &["specs", "sprints", "knowledgebase"];
pub const MAX_IMPORT_FILES: usize = 5_000;
pub const MAX_IMPORT_DEPTH: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSecretReport {
    pub path: String,
    pub findings: Vec<SecretFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub dry_run: bool,
    pub imported: usize,
    pub unchanged: usize,
    pub skipped: Vec<String>,
    pub refused: Vec<RefusedFile>,
    pub mismatched: Vec<String>,
    pub secret_findings: Vec<FileSecretReport>,
    pub verified: bool,
}

fn is_known_junk(name: &str) -> bool {
    matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini") || name.ends_with(".bak")
}

fn classify_file(rel: &str) -> Option<(DocumentKind, DocumentMediaType)> {
    let media = if rel.ends_with(".md") {
        DocumentMediaType::Markdown
    } else if rel.ends_with(".html") {
        DocumentMediaType::Html
    } else if rel.ends_with(".json") {
        DocumentMediaType::Json
    } else if rel.ends_with(".txt") {
        DocumentMediaType::Plain
    } else {
        return None;
    };

    let kind = if rel.starts_with("specs/") {
        if rel.ends_with("/impl.md") {
            DocumentKind::SpecImpl
        } else if rel.starts_with("specs/compiled/") || rel == "specs/in-progress.md" {
            DocumentKind::SpecIndex
        } else {
            DocumentKind::SpecTask
        }
    } else if rel.starts_with("sprints/") {
        if rel.ends_with("/sprint.md") {
            DocumentKind::Sprint
        } else if media == DocumentMediaType::Html {
            DocumentKind::SprintDoc
        } else {
            DocumentKind::Other
        }
    } else if rel.starts_with("knowledgebase/") {
        if rel.ends_with("/README.md") || rel == "knowledgebase/README.md" {
            DocumentKind::KbIndex
        } else {
            DocumentKind::KbNote
        }
    } else {
        return None;
    };

    Some((kind, media))
}

struct ScannedEntry {
    rel: String,
    kind: DocumentKind,
    media_type: DocumentMediaType,
    body: String,
}

fn scan_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    total_files: &mut usize,
    entries: &mut Vec<ScannedEntry>,
    skipped: &mut Vec<String>,
    refused: &mut Vec<RefusedFile>,
) {
    if depth > MAX_IMPORT_DEPTH {
        let rel = dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .to_string_lossy()
            .replace('\\', "/");
        refused.push(RefusedFile {
            path: rel,
            reason: format!("exceeds maximum directory depth ({MAX_IMPORT_DEPTH})"),
        });
        return;
    }
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if dir_meta.file_type().is_symlink() {
        let rel = dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .to_string_lossy()
            .replace('\\', "/");
        refused.push(RefusedFile {
            path: rel,
            reason: "symlinked directory refused".to_string(),
        });
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    children.sort();
    for path in children {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(meta) = fs::symlink_metadata(&path) else {
            refused.push(RefusedFile {
                path: rel,
                reason: "unreadable metadata".to_string(),
            });
            continue;
        };
        if meta.file_type().is_symlink() {
            refused.push(RefusedFile {
                path: rel,
                reason: "symlink refused".to_string(),
            });
            continue;
        }
        if meta.is_dir() {
            scan_dir(
                root,
                &path,
                depth + 1,
                total_files,
                entries,
                skipped,
                refused,
            );
            continue;
        }
        if is_known_junk(name) {
            skipped.push(rel);
            continue;
        }
        if !meta.is_file() {
            refused.push(RefusedFile {
                path: rel,
                reason: "not a regular file".to_string(),
            });
            continue;
        }
        *total_files += 1;
        if *total_files > MAX_IMPORT_FILES {
            refused.push(RefusedFile {
                path: rel,
                reason: format!("exceeds maximum import file count ({MAX_IMPORT_FILES})"),
            });
            continue;
        }
        if let Err(err) = validate_doc_id(&rel) {
            refused.push(RefusedFile {
                path: rel,
                reason: err.to_string(),
            });
            continue;
        }
        let Some((kind, media_type)) = classify_file(&rel) else {
            refused.push(RefusedFile {
                path: rel,
                reason: "unsupported file type".to_string(),
            });
            continue;
        };
        if meta.len() > MAX_DOCUMENT_BYTES as u64 {
            refused.push(RefusedFile {
                path: rel,
                reason: format!("file exceeds {MAX_DOCUMENT_BYTES} bytes"),
            });
            continue;
        }
        match fs::read_to_string(&path) {
            Ok(body) => entries.push(ScannedEntry {
                rel,
                kind,
                media_type,
                body,
            }),
            Err(err) => refused.push(RefusedFile {
                path: rel,
                reason: format!("invalid UTF-8 or unreadable: {err}"),
            }),
        }
    }
}

pub async fn import_workspace<D: FoundryDb>(
    workspace: &Path,
    store: &DocumentStore<D>,
    actor: Actor,
    dry_run: bool,
) -> Result<ImportReport, crate::planning::PlanningError> {
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    let mut refused = Vec::new();
    let mut total_files = 0usize;

    for folder in IMPORT_ROOTS {
        let dir = workspace.join(folder);
        if dir.exists() || fs::symlink_metadata(&dir).is_ok() {
            scan_dir(
                workspace,
                &dir,
                0,
                &mut total_files,
                &mut entries,
                &mut skipped,
                &mut refused,
            );
        }
    }

    let redaction = RedactContext::from_env();
    let mut secret_findings = Vec::new();
    let mut imported = 0usize;
    let mut unchanged = 0usize;
    let mut expected_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for entry in &entries {
        let findings = scan_secrets(&entry.body, &redaction);
        if !findings.is_empty() {
            secret_findings.push(FileSecretReport {
                path: entry.rel.clone(),
                findings,
            });
        }
        expected_bytes.insert(entry.rel.clone(), entry.body.as_bytes().to_vec());
    }

    if dry_run {
        for entry in &entries {
            let hash = sha256_hex(entry.body.as_bytes());
            match store.get(&entry.rel).await? {
                Some(doc) if doc.content_hash == hash => unchanged += 1,
                _ => imported += 1,
            }
        }
        return Ok(ImportReport {
            dry_run: true,
            imported,
            unchanged,
            skipped,
            verified: refused.is_empty(),
            refused,
            mismatched: Vec::new(),
            secret_findings,
        });
    }

    let mut ops = Vec::new();
    for entry in entries {
        let hash = sha256_hex(entry.body.as_bytes());
        if let Some(doc) = store.get(&entry.rel).await?
            && doc.content_hash == hash
        {
            unchanged += 1;
            continue;
        }
        ops.push(DocWriteOp {
            id: entry.rel,
            kind: entry.kind,
            media_type: entry.media_type,
            body: entry.body,
            meta: json!({}),
            expected: ExpectedRevision::Any,
        });
        imported += 1;
    }

    for chunk in ops.chunks(50) {
        store.batch(chunk.to_vec(), actor.clone()).await?;
    }

    let proof_dir =
        std::env::temp_dir().join(format!("tandem-import-proof-{}", uuid::Uuid::new_v4()));
    let _ = export_documents(store.repo(), &proof_dir, false)
        .await
        .map_err(|e| crate::planning::PlanningError::Invalid(e.to_string()))?;
    let mut mismatched = Vec::new();
    for (rel, orig) in &expected_bytes {
        let exported = proof_dir.join(rel);
        match fs::read(&exported) {
            Ok(bytes) if bytes == *orig => {}
            _ => mismatched.push(rel.clone()),
        }
    }
    let _ = fs::remove_dir_all(&proof_dir);

    let verified = mismatched.is_empty() && refused.is_empty();
    Ok(ImportReport {
        dry_run: false,
        imported,
        unchanged,
        skipped,
        refused,
        mismatched,
        secret_findings,
        verified,
    })
}

/// Persists pre-validated Factory Mode spec artifacts into the shared workspace
/// store as one atomic phase batch using the store's next phase number.
pub async fn export_specs_to_store<D: FoundryDb>(
    store: &crate::factory::store::FactoryStore,
    workspace: &Path,
    run_id: &str,
    caller: &crate::factory::approval::Caller<'_>,
    doc_store: &DocumentStore<D>,
    actor: Actor,
) -> Result<crate::factory::handoff::ExportSpecsResult, crate::factory::handoff::HandoffError> {
    use crate::factory::handoff::{ExportSpecsResult, HandoffError, collect_run_specs};
    use crate::planning::StoreDocuments;
    use crate::planning::specs::next_phase_number;

    let (target_slug, raw_files) = collect_run_specs(store, workspace, run_id, caller)?;
    let docs = StoreDocuments::new(doc_store.clone(), actor.clone());
    let num = next_phase_number(&docs)
        .await
        .map_err(|e| HandoffError::InvalidInput(e.to_string()))?;
    let phase_dir = format!("p-{num:03}-{target_slug}");

    let mut ops = Vec::with_capacity(raw_files.len());
    let mut files = Vec::with_capacity(raw_files.len());
    for (rel, body) in raw_files {
        let id = format!("specs/{phase_dir}/{rel}");
        let kind = if rel == "impl.md" {
            DocumentKind::SpecImpl
        } else if rel.ends_with(".md") && rel.starts_with("t-") {
            DocumentKind::SpecTask
        } else {
            DocumentKind::SpecIndex
        };
        files.push(rel);
        ops.push(DocWriteOp {
            id,
            kind,
            media_type: DocumentMediaType::Markdown,
            body,
            meta: json!({ "factory_run": run_id }),
            expected: ExpectedRevision::New,
        });
    }
    doc_store
        .batch(ops, actor)
        .await
        .map_err(|e| HandoffError::InvalidInput(e.to_string()))?;

    Ok(ExportSpecsResult {
        destination: PathBuf::from(format!("specs/{phase_dir}")),
        phase_dir,
        files,
    })
}
