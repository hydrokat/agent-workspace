use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tandem::foundry::store::backup::{
    BackupError, create_backup, ensure_store_present, export_documents, load_and_verify_bundle,
    prune_backups, restore_into_store, verify_store,
};
use tandem::foundry::store::bootstrap::ensure_root_gitignore_has_factory;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, FoundryDb, Table};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("store_bak_{tag}_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    }
}

#[tokio::test]
async fn backup_verify_restore_and_export_round_trip() {
    let backup_dir = TempDir::new("dir");
    let export_dir = TempDir::new("export");
    let src_repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let docs = DocumentStore::new(src_repo.clone());
    let body = "# Title\r\nexact bytes — 日本語";
    docs.put(
        DocWriteOp {
            id: "specs/p-050/t-006.md".to_string(),
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: body.to_string(),
            meta: json!({}),
            expected: ExpectedRevision::New,
        },
        user(),
    )
    .await
    .unwrap();

    let info = create_backup(&src_repo, &backup_dir.0).await.unwrap();
    assert_eq!(info.document_count, 1);
    assert_eq!(
        fs::metadata(&backup_dir.0).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&info.path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let bundle = load_and_verify_bundle(&info.path).unwrap();
    let dst_repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    restore_into_store(&bundle, &dst_repo).await.unwrap();
    let verify = verify_store(&dst_repo).await.unwrap();
    assert_eq!(verify.ok, 1);
    assert!(verify.problems.is_empty());

    let exported = export_documents(&dst_repo, &export_dir.0, false)
        .await
        .unwrap();
    assert_eq!(exported.exported, 1);
    assert_eq!(
        fs::read_to_string(export_dir.0.join("specs/p-050/t-006.md")).unwrap(),
        body
    );

    let refused = export_documents(&dst_repo, &export_dir.0, false).await;
    assert!(matches!(refused, Err(BackupError::ExportDirNotEmpty(_))));
    assert!(
        export_documents(&dst_repo, &export_dir.0, true)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn tampered_backup_and_traversal_ids_are_refused() {
    let dir = TempDir::new("tamper");
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let docs = DocumentStore::new(repo.clone());
    docs.put(
        DocWriteOp {
            id: "knowledgebase/a.md".to_string(),
            kind: DocumentKind::KbNote,
            media_type: DocumentMediaType::Markdown,
            body: "clean".to_string(),
            meta: json!({}),
            expected: ExpectedRevision::New,
        },
        user(),
    )
    .await
    .unwrap();

    let info = create_backup(&repo, &dir.0).await.unwrap();
    let mut raw: serde_json::Value =
        serde_json::from_slice(&fs::read(&info.path).unwrap()).unwrap();
    raw["records"]["document"]["knowledgebase/a.md"]["body"] = json!("tampered");
    fs::write(&info.path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert!(matches!(
        load_and_verify_bundle(&info.path),
        Err(BackupError::Integrity(_))
    ));

    let bad_db = Arc::new(FakeFoundryDb::new());
    let mut doc = repo
        .db()
        .get(Table::Document, "knowledgebase/a.md")
        .await
        .unwrap()
        .unwrap();
    doc["body"] = json!("corrupted");
    bad_db
        .upsert(Table::Document, "../escape.md", doc)
        .await
        .unwrap();
    let bad_report = verify_store(&Repo::new(bad_db)).await.unwrap();
    assert_eq!(bad_report.problems.len(), 1);
}

#[test]
fn prune_backups_keeps_daily_and_weekly_limits() {
    let dir = TempDir::new("prune");
    let day = 86_400u64;
    for i in 0..30u64 {
        let path = dir
            .0
            .join(format!("backup-{}-abcd1234.json", 1_700_000_000 + i * day));
        fs::write(path, "{}").unwrap();
    }
    let removed = prune_backups(&dir.0, 14, 8).unwrap();
    assert!(
        removed >= 10,
        "expected pruning of old backups, removed {removed}"
    );
}

#[test]
fn missing_store_and_root_gitignore_guard() {
    let ws = TempDir::new("guard");
    let factory = ws.0.join(".factory");
    fs::create_dir_all(&factory).unwrap();
    assert!(matches!(
        ensure_store_present(&factory, true),
        Err(BackupError::MissingStore(_))
    ));
    assert!(ensure_store_present(&factory, false).is_ok());

    assert!(ensure_root_gitignore_has_factory(&ws.0).unwrap());
    assert!(!ensure_root_gitignore_has_factory(&ws.0).unwrap());
    assert!(
        fs::read_to_string(ws.0.join(".gitignore"))
            .unwrap()
            .contains(".factory/")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_restore_backup_verifies_into_temp_store_without_touching_live_data() {
    use tandem::foundry::store::backup::test_restore_backup;

    let ws = TempDir::new("verify-only");
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let store = DocumentStore::new(repo.clone());
    store
        .put(
            DocWriteOp {
                id: "specs/p-001/impl.md".into(),
                kind: DocumentKind::SpecImpl,
                media_type: DocumentMediaType::Markdown,
                body: "# Backup test\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            user(),
        )
        .await
        .unwrap();

    let info = create_backup(&repo, &ws.0.join("backups")).await.unwrap();
    let report = test_restore_backup(&info.path).await.unwrap();
    assert_eq!(report.documents, 1);
    assert!(report.records >= 2);
}
