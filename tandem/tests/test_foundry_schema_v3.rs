use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tandem::foundry::store::migrate::{SCHEMA_VERSION, SchemaUpgrade, upgrade_schema};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::{Repo, sha256_hex};
use tandem::foundry::store::{
    FakeFoundryDb, FoundryDb, FoundryDbError, MAX_DOCUMENT_BYTES, SCHEMA, SurrealKvDb, Table,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("schema_v3_{tag}_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn actor() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    }
}

fn doc_record(id: &str, body: &str) -> DocumentRecord {
    DocumentRecord {
        id: id.to_string(),
        kind: DocumentKind::SpecTask,
        body: body.to_string(),
        media_type: DocumentMediaType::Markdown,
        content_hash: sha256_hex(body.as_bytes()),
        revision: 1,
        deleted: false,
        meta: json!({"status": "Pending"}),
        updated_by: actor(),
        updated_at: 1_000.0,
    }
}

fn rev_record(id: &str, doc_id: &str, revision: u64, body: &str) -> DocumentRevisionRecord {
    DocumentRevisionRecord {
        id: id.to_string(),
        document: doc_id.to_string(),
        revision,
        body: body.to_string(),
        content_hash: sha256_hex(body.as_bytes()),
        deleted: false,
        actor: actor(),
        at: 1_000.0,
    }
}

async fn contract_round_trip_and_assertions<D: FoundryDb>(db: Arc<D>) {
    let repo = Repo::new(db.clone());
    let doc = doc_record("specs/p-050/t-002.md", "# Task\nBody");
    repo.put(doc.clone()).await.unwrap();
    assert_eq!(
        repo.get::<DocumentRecord>(&doc.id).await.unwrap(),
        Some(doc)
    );

    let rev = rev_record(
        "specs/p-050/t-002.md@1",
        "specs/p-050/t-002.md",
        1,
        "# Task\nBody",
    );
    repo.put(rev.clone()).await.unwrap();
    assert_eq!(
        repo.get::<DocumentRevisionRecord>(&rev.id).await.unwrap(),
        Some(rev)
    );

    let meta = WorkspaceMetaRecord {
        id: WORKSPACE_META_ID.to_string(),
        authority: WorkspaceAuthority::Files,
        workspace_id: "ws-123".to_string(),
        migrated_at: None,
        migration: None,
    };
    repo.put(meta.clone()).await.unwrap();
    assert_eq!(
        repo.get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
            .await
            .unwrap(),
        Some(meta)
    );

    let hash = sha256_hex(b"ok");
    let bad_kind = json!({
        "kind": "bogus",
        "body": "ok",
        "media_type": "text/markdown",
        "content_hash": hash,
        "revision": 1,
        "meta": {},
        "updated_by": {"kind": "user", "id": "u"},
        "updated_at": 1.0,
    });
    assert!(
        db.upsert(Table::Document, "bad-kind", bad_kind)
            .await
            .is_err()
    );

    let bad_media = json!({
        "kind": "kb_note",
        "body": "ok",
        "media_type": "application/octet-stream",
        "content_hash": hash,
        "revision": 1,
        "meta": {},
        "updated_by": {"kind": "user", "id": "u"},
        "updated_at": 1.0,
    });
    assert!(
        db.upsert(Table::Document, "bad-media", bad_media)
            .await
            .is_err()
    );

    let oversized = "a".repeat(MAX_DOCUMENT_BYTES + 1);
    let too_big = json!({
        "kind": "kb_note",
        "body": oversized,
        "media_type": "text/markdown",
        "content_hash": sha256_hex(oversized.as_bytes()),
        "revision": 1,
        "meta": {},
        "updated_by": {"kind": "user", "id": "u"},
        "updated_at": 1.0,
    });
    assert!(
        db.upsert(Table::Document, "too-big", too_big)
            .await
            .is_err()
    );

    let too_big_rev = json!({
        "document": "specs/p-050/t-002.md",
        "revision": 2,
        "body": oversized,
        "content_hash": sha256_hex(oversized.as_bytes()),
        "actor": {"kind": "user", "id": "u"},
        "at": 2.0,
    });
    assert!(
        db.upsert(Table::DocumentRevision, "too-big-rev", too_big_rev)
            .await
            .is_err()
    );

    let bad_rev_zero = json!({
        "document": "specs/p-050/t-002.md",
        "revision": 0,
        "body": "ok",
        "content_hash": hash,
        "actor": {"kind": "user", "id": "u"},
        "at": 2.0,
    });
    assert!(
        db.upsert(Table::DocumentRevision, "rev-0", bad_rev_zero)
            .await
            .is_err()
    );

    let bad_authority = json!({
        "authority": "magic",
        "workspace_id": "ws-123",
    });
    assert!(
        db.upsert(Table::WorkspaceMeta, "bad-meta", bad_authority)
            .await
            .is_err()
    );
}

#[test]
fn schema_defines_v3_tables_and_indexes() {
    for table in [
        Table::Document,
        Table::DocumentRevision,
        Table::WorkspaceMeta,
    ] {
        let statement = format!("DEFINE TABLE OVERWRITE {} SCHEMAFULL;", table.name());
        assert!(SCHEMA.contains(&statement), "{statement}");
    }
    assert!(SCHEMA.contains("DEFINE INDEX IF NOT EXISTS document_kind ON document FIELDS kind;"));
    assert!(SCHEMA.contains(
        "DEFINE INDEX IF NOT EXISTS document_revision_document ON document_revision FIELDS document;"
    ));
    assert!(SCHEMA.contains(
        "DEFINE INDEX IF NOT EXISTS document_revision_doc_rev ON document_revision FIELDS document, revision UNIQUE;"
    ));
    assert_eq!(SCHEMA_VERSION, 3);
}

#[tokio::test]
async fn fake_and_surreal_pass_v3_contract() {
    contract_round_trip_and_assertions(Arc::new(FakeFoundryDb::new())).await;

    let dir = TempDir::new("contract");
    let db = Arc::new(SurrealKvDb::open(&dir.0).await.unwrap());
    contract_round_trip_and_assertions(db).await;
}

#[tokio::test]
async fn v2_store_upgrades_to_v3_in_one_transaction_and_is_audited() {
    let db = Arc::new(FakeFoundryDb::new());
    db.upsert(
        Table::SchemaVersion,
        "main",
        json!({"version": 2, "migrated_at": 10.0}),
    )
    .await
    .unwrap();
    db.upsert(
        Table::Task,
        "p-001/t-001",
        json!({
            "code": "t-001", "title": "existing", "owned_paths": [], "depends_on": [],
            "status": "QUEUED", "objectives_done": 0, "objectives_total": 1,
            "progress_pct": 0.0, "retry_count": 0, "review_rounds": 0
        }),
    )
    .await
    .unwrap();

    let result = upgrade_schema(db.as_ref(), 200.0).await.unwrap();
    assert_eq!(
        result,
        SchemaUpgrade::Migrated {
            from: 2,
            tasks: 0,
            slots: 0
        }
    );

    let repo = Repo::new(db.clone());
    assert_eq!(repo.schema_version().await.unwrap(), 3);
    let meta = repo
        .get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
        .await
        .unwrap()
        .expect("workspace_meta:main created");
    assert_eq!(meta.authority, WorkspaceAuthority::Files);
    assert!(!meta.workspace_id.is_empty());

    let audit = repo
        .get::<AuditRecord>("schema-migrate-2-3")
        .await
        .unwrap()
        .expect("migration audit entry");
    assert_eq!(audit.details["from"], json!(2));
    assert_eq!(audit.details["to"], json!(3));
    assert_eq!(audit.actor.kind, ActorKind::System);

    assert_eq!(
        upgrade_schema(db.as_ref(), 300.0).await.unwrap(),
        SchemaUpgrade::Current
    );
}

#[tokio::test]
async fn failed_v2_to_v3_upgrade_leaves_version_2_unchanged() {
    let db = FakeFoundryDb::new();
    db.upsert(
        Table::SchemaVersion,
        "main",
        json!({"version": 2, "migrated_at": 10.0}),
    )
    .await
    .unwrap();
    db.upsert(
        Table::Task,
        "p-001/t-001",
        json!({
            "code": "t-001", "title": "kept", "owned_paths": [], "depends_on": [],
            "status": "QUEUED", "objectives_done": 0, "objectives_total": 1,
            "progress_pct": 0.0, "retry_count": 0, "review_rounds": 0
        }),
    )
    .await
    .unwrap();
    db.fail_next_apply();

    assert!(upgrade_schema(&db, 200.0).await.is_err());
    assert_eq!(
        db.get(Table::SchemaVersion, "main").await.unwrap().unwrap()["version"],
        json!(2)
    );
    assert!(
        db.get(Table::WorkspaceMeta, WORKSPACE_META_ID)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.get(Table::AuditLog, "schema-migrate-2-3")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn database_newer_than_executable_is_refused_with_versions_named() {
    let db = FakeFoundryDb::new();
    db.upsert(
        Table::SchemaVersion,
        "main",
        json!({"version": 99, "migrated_at": 10.0}),
    )
    .await
    .unwrap();

    let err = upgrade_schema(&db, 200.0).await.unwrap_err();
    assert!(matches!(err, FoundryDbError::InvalidInput(_)), "{err}");
    let msg = err.to_string();
    assert!(msg.contains("99"), "{msg}");
    assert!(msg.contains("3"), "{msg}");
}

#[tokio::test]
async fn surreal_open_refuses_future_schema_version() {
    let dir = TempDir::new("future");
    {
        let db = SurrealKvDb::open(&dir.0).await.unwrap();
        db.upsert(
            Table::SchemaVersion,
            "main",
            json!({"version": 7, "migrated_at": 10.0}),
        )
        .await
        .unwrap();
        db.close().await;
    }

    let err = match SurrealKvDb::open(&dir.0).await {
        Ok(_) => panic!("expected newer schema version to be refused"),
        Err(err) => err,
    };
    let msg = err.to_string();
    assert!(msg.contains('7') && msg.contains('3'), "{msg}");
}
