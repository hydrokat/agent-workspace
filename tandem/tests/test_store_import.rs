use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::DocumentStore;
use tandem::foundry::store::models::{Actor, ActorKind};
use tandem::foundry::store::repo::Repo;
use tandem::planning::import::import_workspace;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("store_imp_{tag}_{}", uuid::Uuid::new_v4()));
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
async fn dry_run_import_idempotency_junk_skip_and_refusals() {
    let ws = TempDir::new("main");
    fs::create_dir_all(ws.0.join("specs/p-001-demo")).unwrap();
    fs::create_dir_all(ws.0.join("sprints/s-001-demo")).unwrap();
    fs::create_dir_all(ws.0.join("knowledgebase")).unwrap();

    fs::write(ws.0.join("specs/p-001-demo/impl.md"), "# Plan\r\nexact").unwrap();
    fs::write(ws.0.join("sprints/s-001-demo/sprint.md"), "# Sprint").unwrap();
    fs::write(ws.0.join("knowledgebase/note.md"), "# Note").unwrap();
    fs::write(ws.0.join("knowledgebase/.DS_Store"), "junk").unwrap();
    fs::write(ws.0.join("knowledgebase/old.md.bak"), "backup").unwrap();
    fs::write(ws.0.join("knowledgebase/weird.bin"), "unknown").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(
        ws.0.join("knowledgebase/note.md"),
        ws.0.join("knowledgebase/link.md"),
    )
    .unwrap();

    let store = DocumentStore::new(Repo::new(Arc::new(FakeFoundryDb::new())));

    let dry = import_workspace(&ws.0, &store, user(), true).await.unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.imported, 3);
    assert_eq!(dry.skipped.len(), 2);
    assert!(!dry.refused.is_empty());
    assert!(!dry.verified);
    assert!(
        store
            .get("specs/p-001-demo/impl.md")
            .await
            .unwrap()
            .is_none()
    );

    let real = import_workspace(&ws.0, &store, user(), false)
        .await
        .unwrap();
    assert_eq!(real.imported, 3);
    assert!(real.mismatched.is_empty());
    assert!(!real.verified, "refused files must make verified false");
    assert_eq!(
        store
            .get("specs/p-001-demo/impl.md")
            .await
            .unwrap()
            .unwrap()
            .body,
        "# Plan\r\nexact"
    );

    let second = import_workspace(&ws.0, &store, user(), false)
        .await
        .unwrap();
    assert_eq!(second.imported, 0);
    assert_eq!(second.unchanged, 3);
}

#[tokio::test]
async fn clean_workspace_import_passes_byte_for_byte_proof() {
    let ws = TempDir::new("clean");
    fs::create_dir_all(ws.0.join("specs/p-001-demo")).unwrap();
    fs::write(
        ws.0.join("specs/p-001-demo/t-001.md"),
        "# 日本語\r\nno newline",
    )
    .unwrap();

    let store = DocumentStore::new(Repo::new(Arc::new(FakeFoundryDb::new())));
    let report = import_workspace(&ws.0, &store, user(), false)
        .await
        .unwrap();
    assert!(report.verified, "{report:?}");
    assert_eq!(report.imported, 1);
    assert!(report.refused.is_empty());
    assert!(report.mismatched.is_empty());
}
