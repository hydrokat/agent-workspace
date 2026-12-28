//! Store backup, verified restore, byte-for-byte export, and integrity checks.
//! Uses `serde_json` and `sha2` (already in `Cargo.lock`) to avoid new dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::documents::validate_doc_id;
use super::models::{
    Actor, ActorKind, DocumentRecord, DocumentRevisionRecord, WORKSPACE_META_ID,
    WorkspaceMetaRecord,
};
use super::repo::{Repo, sha256_hex};
use super::{
    FoundryDb, FoundryDbError, MAX_DOCUMENT_BYTES, SurrealKvDb, Table, Write, guard_symlink,
    private_dir, private_file,
};
use crate::factory::store::write_atomic;

pub const BACKUP_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_KEEP_DAILY: usize = 14;
pub const DEFAULT_KEEP_WEEKLY: usize = 8;
pub const EXPORT_MARKER_FILE: &str = ".tandem-export.json";
const DAY_SECS: i64 = 86_400;
const WEEK_SECS: i64 = 7 * DAY_SECS;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackupBundle {
    pub format_version: u32,
    pub workspace_id: String,
    pub schema_version: u32,
    pub created_at: f64,
    pub payload_sha256: String,
    pub document_hashes: BTreeMap<String, String>,
    pub records: BTreeMap<String, BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub created_at: u64,
    pub size_bytes: u64,
    pub document_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyProblem {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyReport {
    pub total: usize,
    pub ok: usize,
    pub problems: Vec<VerifyProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportReport {
    pub exported: usize,
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreReport {
    pub documents: usize,
    pub records: usize,
    pub backup_path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("agent-marked terminal cannot run {0}; run it from your own terminal")]
    AgentForbidden(&'static str),
    #[error("refusing unsafe archive or export path: {0}")]
    UnsafePath(String),
    #[error("backup integrity check failed: {0}")]
    Integrity(String),
    #[error("export directory is not empty (pass --force for an earlier tandem export): {}", .0.display())]
    ExportDirNotEmpty(PathBuf),
    #[error("workspace expects a store database, but none exists at {}; restore a backup with `tandem store restore`", .0.display())]
    MissingStore(PathBuf),
    #[error(transparent)]
    Db(#[from] FoundryDbError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub fn require_human_caller(action: &'static str) -> Result<(), BackupError> {
    for var in ["TANDEM_ROLE", "TANDEM_AGENT_ROLE", "TANDEM_SLOT"] {
        if std::env::var(var).is_ok_and(|v| !v.trim().is_empty()) {
            return Err(BackupError::AgentForbidden(action));
        }
    }
    Ok(())
}

pub fn default_backup_dir(workspace_id: &str) -> Result<PathBuf, BackupError> {
    let base = if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg)
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home).join(".local").join("state")
    } else {
        return Err(BackupError::UnsafePath(
            "neither XDG_STATE_HOME nor HOME is set".to_string(),
        ));
    };
    if workspace_id.is_empty()
        || workspace_id.contains('/')
        || workspace_id.contains('\\')
        || workspace_id == "."
        || workspace_id == ".."
    {
        return Err(BackupError::UnsafePath(workspace_id.to_string()));
    }
    Ok(base.join("tandem").join("backups").join(workspace_id))
}

fn canonical_payload_hash(
    records: &BTreeMap<String, BTreeMap<String, Value>>,
) -> Result<String, BackupError> {
    Ok(sha256_hex(&serde_json::to_vec(records)?))
}

fn table_by_name(name: &str) -> Option<Table> {
    Table::ALL.into_iter().find(|t| t.name() == name)
}

pub fn ensure_store_present(factory_dir: &Path, expects_store: bool) -> Result<(), BackupError> {
    let state_db = factory_dir.join("state.db");
    if expects_store {
        let missing = !state_db.is_dir()
            || fs::read_dir(&state_db)
                .map(|mut it| it.next().is_none())
                .unwrap_or(true);
        if missing {
            return Err(BackupError::MissingStore(state_db));
        }
    }
    Ok(())
}

pub async fn create_backup<D: FoundryDb>(
    repo: &Repo<D>,
    backup_dir: &Path,
) -> Result<BackupInfo, BackupError> {
    guard_symlink(backup_dir)?;
    private_dir(backup_dir)?;

    let schema_version = repo.schema_version().await?;
    let meta = repo.get::<WorkspaceMetaRecord>(WORKSPACE_META_ID).await?;
    let workspace_id = meta
        .map(|m| m.workspace_id)
        .unwrap_or_else(|| "unknown".to_string());

    let mut records: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let mut document_hashes: BTreeMap<String, String> = BTreeMap::new();
    for table in Table::ALL {
        let rows = repo.db().list(table).await?;
        if rows.is_empty() {
            continue;
        }
        let mut table_map = BTreeMap::new();
        for (id, doc) in rows {
            if table == Table::Document
                && let Some(hash) = doc.get("content_hash").and_then(Value::as_str)
            {
                document_hashes.insert(id.clone(), hash.to_string());
            }
            table_map.insert(id, doc);
        }
        records.insert(table.name().to_string(), table_map);
    }

    let created_at = repo.now();
    let payload_sha256 = canonical_payload_hash(&records)?;
    let bundle = BackupBundle {
        format_version: BACKUP_FORMAT_VERSION,
        workspace_id,
        schema_version,
        created_at,
        payload_sha256,
        document_hashes,
        records,
    };

    let stamp = created_at.max(0.0) as u64;
    let file_path = backup_dir.join(format!(
        "backup-{stamp}-{}.json",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    guard_symlink(&file_path)?;
    let bytes = serde_json::to_vec(&bundle)?;
    write_atomic(&file_path, &bytes)
        .map_err(|e| BackupError::Db(FoundryDbError::Backend(e.to_string())))?;
    private_file(&file_path)?;

    let _ = prune_backups(backup_dir, DEFAULT_KEEP_DAILY, DEFAULT_KEEP_WEEKLY)?;

    Ok(BackupInfo {
        path: file_path,
        created_at: stamp,
        size_bytes: bytes.len() as u64,
        document_count: bundle.document_hashes.len(),
    })
}

pub fn load_and_verify_bundle(path: &Path) -> Result<BackupBundle, BackupError> {
    guard_symlink(path)?;
    let bytes = fs::read(path)?;
    let bundle: BackupBundle = serde_json::from_slice(&bytes)?;
    if bundle.format_version != BACKUP_FORMAT_VERSION {
        return Err(BackupError::Integrity(format!(
            "unsupported backup format version {}",
            bundle.format_version
        )));
    }
    let computed = canonical_payload_hash(&bundle.records)?;
    if computed != bundle.payload_sha256 {
        return Err(BackupError::Integrity(
            "payload checksum mismatch".to_string(),
        ));
    }
    for name in bundle.records.keys() {
        if table_by_name(name).is_none() {
            return Err(BackupError::Integrity(format!("unknown table {name:?}")));
        }
    }
    if let Some(docs) = bundle.records.get(Table::Document.name()) {
        for (id, doc) in docs {
            validate_doc_id(id).map_err(|e| BackupError::UnsafePath(e.to_string()))?;
            let body = doc
                .get("body")
                .and_then(Value::as_str)
                .ok_or_else(|| BackupError::Integrity(format!("document {id} missing body")))?;
            let expected = bundle.document_hashes.get(id).ok_or_else(|| {
                BackupError::Integrity(format!("document {id} missing hash entry"))
            })?;
            let actual = sha256_hex(body.as_bytes());
            if actual != *expected {
                return Err(BackupError::Integrity(format!(
                    "document {id} content hash mismatch"
                )));
            }
        }
    }
    Ok(bundle)
}

pub fn prune_backups(
    backup_dir: &Path,
    keep_daily: usize,
    keep_weekly: usize,
) -> Result<usize, BackupError> {
    if !backup_dir.is_dir() {
        return Ok(0);
    }
    let mut entries: Vec<(u64, PathBuf)> = Vec::new();
    for entry in fs::read_dir(backup_dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !name.starts_with("backup-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stamp = name
            .strip_prefix("backup-")
            .and_then(|rest| rest.split('-').next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        entries.push((stamp, path));
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut kept_days: BTreeSet<i64> = BTreeSet::new();
    let mut kept_weeks: BTreeSet<i64> = BTreeSet::new();
    let mut removed = 0usize;

    for (stamp, path) in entries {
        let day = stamp as i64 / DAY_SECS;
        let week = stamp as i64 / WEEK_SECS;
        let keep_for_day = kept_days.len() < keep_daily && kept_days.insert(day);
        let keep_for_week = kept_weeks.len() < keep_weekly && kept_weeks.insert(week);
        if !keep_for_day && !keep_for_week {
            fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

pub async fn restore_into_store<D: FoundryDb>(
    bundle: &BackupBundle,
    repo: &Repo<D>,
) -> Result<usize, BackupError> {
    let mut writes = Vec::new();
    for (table_name, rows) in &bundle.records {
        let table = table_by_name(table_name)
            .ok_or_else(|| BackupError::Integrity(format!("unknown table {table_name:?}")))?;
        for (id, doc) in rows {
            if table == Table::Document {
                validate_doc_id(id).map_err(|e| BackupError::UnsafePath(e.to_string()))?;
            }
            writes.push(Write::Upsert {
                table,
                id: id.clone(),
                doc: doc.clone(),
            });
        }
    }
    repo.db().apply(writes).await?;
    let report = verify_store(repo).await?;
    if !report.problems.is_empty() {
        return Err(BackupError::Integrity(format!(
            "restored store failed verification: {:?}",
            report.problems
        )));
    }
    repo.audit(
        Actor {
            kind: ActorKind::User,
            id: "cli".to_string(),
        },
        "store.restore",
        "state.db",
        json!({
            "workspace_id": bundle.workspace_id,
            "documents": bundle.document_hashes.len(),
            "payload_sha256": bundle.payload_sha256,
        }),
    )
    .await?;
    Ok(bundle.records.values().map(BTreeMap::len).sum())
}

pub async fn restore_factory_db(
    backup_path: &Path,
    factory_dir: &Path,
) -> Result<RestoreReport, BackupError> {
    require_human_caller("restore")?;
    let bundle = load_and_verify_bundle(backup_path)?;
    guard_symlink(factory_dir)?;
    private_dir(factory_dir)?;

    let temp_factory = factory_dir.join(format!(".restore-tmp-{}", uuid::Uuid::new_v4().simple()));
    private_dir(&temp_factory)?;
    let temp_db = SurrealKvDb::open(&temp_factory).await?;
    let temp_repo = Repo::new(std::sync::Arc::new(temp_db));
    let count = match restore_into_store(&bundle, &temp_repo).await {
        Ok(c) => c,
        Err(err) => {
            drop(temp_repo);
            let _ = fs::remove_dir_all(&temp_factory);
            return Err(err);
        }
    };
    drop(temp_repo);
    let engine_lock = temp_factory.join("state.db").join("LOCK");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let Ok(file) = fs::OpenOptions::new().write(true).open(&engine_lock) else {
            break;
        };
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            _ => break,
        }
    }

    let live_db = factory_dir.join("state.db");
    let prev_db = factory_dir.join(format!("state.db.prev-{}", uuid::Uuid::new_v4().simple()));
    if live_db.exists() {
        fs::rename(&live_db, &prev_db)?;
    }
    if let Err(err) = fs::rename(temp_factory.join("state.db"), &live_db) {
        if prev_db.exists() {
            let _ = fs::rename(&prev_db, &live_db);
        }
        let _ = fs::remove_dir_all(&temp_factory);
        return Err(err.into());
    }
    let _ = fs::remove_dir_all(&temp_factory);
    if prev_db.exists() {
        let _ = fs::remove_dir_all(&prev_db);
    }

    Ok(RestoreReport {
        documents: bundle.document_hashes.len(),
        records: count,
        backup_path: backup_path.to_path_buf(),
    })
}

/// Restores a backup into a throwaway database and verifies every document without touching the live store.
pub async fn test_restore_backup(backup_path: &Path) -> Result<RestoreReport, BackupError> {
    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let bundle = load_and_verify_bundle(backup_path)?;
    let temp_factory = std::env::temp_dir().join(format!(
        "tandem-test-restore-{}",
        uuid::Uuid::new_v4().simple()
    ));
    private_dir(&temp_factory)?;
    let guard = TempDirGuard(temp_factory);
    let temp_db = SurrealKvDb::open(&guard.0).await?;
    let temp_repo = Repo::new(std::sync::Arc::new(temp_db));
    let count = restore_into_store(&bundle, &temp_repo).await;
    drop(temp_repo);
    let engine_lock = guard.0.join("state.db").join("LOCK");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let Ok(file) = fs::OpenOptions::new().write(true).open(&engine_lock) else {
            break;
        };
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            _ => break,
        }
    }
    let count = count?;
    Ok(RestoreReport {
        documents: bundle.document_hashes.len(),
        records: count,
        backup_path: backup_path.to_path_buf(),
    })
}

pub async fn verify_store<D: FoundryDb>(repo: &Repo<D>) -> Result<VerifyReport, BackupError> {
    let docs = repo.list::<DocumentRecord>().await?;
    let revs = repo.list::<DocumentRevisionRecord>().await?;
    let mut latest_rev_hash: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for rev in revs {
        let entry = latest_rev_hash
            .entry(rev.document)
            .or_insert((rev.revision, rev.content_hash.clone()));
        if rev.revision >= entry.0 {
            *entry = (rev.revision, rev.content_hash);
        }
    }

    let mut problems = Vec::new();
    let mut ok = 0usize;
    for doc in &docs {
        if let Err(err) = validate_doc_id(&doc.id) {
            problems.push(VerifyProblem {
                id: doc.id.clone(),
                reason: err.to_string(),
            });
            continue;
        }
        if doc.body.len() > MAX_DOCUMENT_BYTES {
            problems.push(VerifyProblem {
                id: doc.id.clone(),
                reason: format!("body exceeds {MAX_DOCUMENT_BYTES} bytes"),
            });
            continue;
        }
        let actual = sha256_hex(doc.body.as_bytes());
        if actual != doc.content_hash {
            problems.push(VerifyProblem {
                id: doc.id.clone(),
                reason: "content_hash does not match body".to_string(),
            });
            continue;
        }
        if let Some((rev_num, rev_hash)) = latest_rev_hash.get(&doc.id)
            && *rev_num == doc.revision
            && *rev_hash != doc.content_hash
        {
            problems.push(VerifyProblem {
                id: doc.id.clone(),
                reason: "latest revision hash disagrees with document".to_string(),
            });
            continue;
        }
        ok += 1;
    }
    Ok(VerifyReport {
        total: docs.len(),
        ok,
        problems,
    })
}

pub async fn export_documents<D: FoundryDb>(
    repo: &Repo<D>,
    target_dir: &Path,
    force: bool,
) -> Result<ExportReport, BackupError> {
    guard_symlink(target_dir)?;
    if target_dir.exists() {
        let is_empty = fs::read_dir(target_dir)?.next().is_none();
        let has_marker = target_dir.join(EXPORT_MARKER_FILE).is_file();
        if !(is_empty || force && has_marker) {
            return Err(BackupError::ExportDirNotEmpty(target_dir.to_path_buf()));
        }
    } else {
        fs::create_dir_all(target_dir)?;
    }

    let docs = repo.list::<DocumentRecord>().await?;
    let mut exported = 0usize;
    let mut manifest = BTreeMap::new();
    for doc in docs {
        if doc.deleted {
            continue;
        }
        validate_doc_id(&doc.id).map_err(|e| BackupError::UnsafePath(e.to_string()))?;
        let dest = target_dir.join(&doc.id);
        let mut cursor = target_dir.to_path_buf();
        for part in doc.id.split('/') {
            cursor.push(part);
            guard_symlink(&cursor)?;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&dest, doc.body.as_bytes())
            .map_err(|e| BackupError::Db(FoundryDbError::Backend(e.to_string())))?;
        manifest.insert(doc.id, doc.content_hash);
        exported += 1;
    }
    let marker = json!({
        "format_version": BACKUP_FORMAT_VERSION,
        "exported_at": repo.now(),
        "documents": manifest,
    });
    let marker_path = target_dir.join(EXPORT_MARKER_FILE);
    guard_symlink(&marker_path)?;
    write_atomic(&marker_path, &serde_json::to_vec_pretty(&marker)?)
        .map_err(|e| BackupError::Db(FoundryDbError::Backend(e.to_string())))?;
    Ok(ExportReport {
        exported,
        dir: target_dir.to_path_buf(),
    })
}
