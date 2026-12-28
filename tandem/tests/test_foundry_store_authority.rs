//! Integration tests verifying Foundry planning, write-back, drift checks,
//! and KB resolution operate directly against `DocumentStore` when
//! `workspace_meta.authority == store` (with no `specs/` or `sprints/` on disk).

use std::sync::Arc;

use serde_json::json;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::{MarkdownSync, Section, WriteBack};

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "test".into(),
    }
}

#[tokio::test]
async fn foundry_sync_write_back_and_drift_use_document_store_without_disk_folders() {
    let tmp = std::env::temp_dir().join(format!("store_auth_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(WorkspaceMetaRecord {
        id: WORKSPACE_META_ID.into(),
        authority: WorkspaceAuthority::Store,
        workspace_id: "ws-store".into(),
        migrated_at: None,
        migration: None,
    })
    .await
    .unwrap();

    let store = DocumentStore::new(repo.clone());
    store
        .put(
            DocWriteOp {
                id: "specs/p-001-demo/impl.md".into(),
                kind: DocumentKind::SpecImpl,
                media_type: DocumentMediaType::Markdown,
                body: "# p-001\n\n| Task | Status |\n|---|---|\n| t-001 | Pending |\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            system(),
        )
        .await
        .unwrap();
    store
        .put(
            DocWriteOp {
                id: "specs/p-001-demo/t-001.md".into(),
                kind: DocumentKind::SpecTask,
                media_type: DocumentMediaType::Markdown,
                body: "# t-001: Wire store\n\n## Objectives\n- [ ] Move sync to store\n\n## Affected Paths\n- `src/lib.rs`\n\n## Status\n- [ ] Pending\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            system(),
        )
        .await
        .unwrap();
    store
        .put(
            DocWriteOp {
                id: "sprints/s-001-demo/sprint.md".into(),
                kind: DocumentKind::Sprint,
                media_type: DocumentMediaType::Markdown,
                body: "# s-001\n\n**Status:** open\n\n- p-001-demo\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            system(),
        )
        .await
        .unwrap();

    let sync = MarkdownSync::new(repo.clone(), &tmp);
    assert!(sync.is_store_authority().await.unwrap());
    let report = sync.sync_all().await.unwrap();
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    let task = repo
        .get::<TaskRecord>("p-001-demo/t-001")
        .await
        .unwrap()
        .expect("task synced from store");
    assert_eq!(task.sprint.as_deref(), Some("s-001-demo"));
    assert_eq!(task.objectives_total, 1);
    assert_eq!(task.objectives_done, 0);

    let before_hashes = sync.stored_plan_hashes("p-001-demo").await.unwrap();
    assert!(before_hashes.contains_key("impl.md"));
    assert!(before_hashes.contains_key("t-001.md"));

    sync.write_back_checklist_and_status(WriteBack {
        spec: "p-001-demo".into(),
        task: "t-001".into(),
        ticks: vec![(Section::Objectives, 0)],
        status: Some(TaskStatus::Merged),
    })
    .await
    .unwrap();

    let after_hashes = sync.stored_plan_hashes("p-001-demo").await.unwrap();
    assert_ne!(before_hashes["t-001.md"], after_hashes["t-001.md"]);
    let updated_doc = store
        .get("specs/p-001-demo/t-001.md")
        .await
        .unwrap()
        .unwrap();
    assert!(updated_doc.body.contains("- [x] Move sync to store"));
    let updated_task = repo
        .get::<TaskRecord>("p-001-demo/t-001")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_task.status, TaskStatus::Merged);
    assert_eq!(updated_task.objectives_done, 1);
    assert!(
        !tmp.join("specs").exists(),
        "must not create specs/ on disk"
    );
    assert!(
        !tmp.join("sprints").exists(),
        "must not create sprints/ on disk"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn plan_review_drift_manifest_and_next_phase_use_document_store_without_disk_folders() {
    use tandem::foundry::orchestrator::Orchestrator;
    use tandem::foundry::orchestrator::build_gate::BuildGate;
    use tandem::foundry::orchestrator::intake::IdeaIntake;
    use tandem::foundry::orchestrator::plan_review::PlanReview;
    use tandem::foundry::orchestrator::planner::{Planner, PlannerConfig};
    use tandem::foundry::runner::mock::MockAgentRunner;
    use tandem::foundry::store::manifest::{check_manifest, parse_manifest};

    let tmp = std::env::temp_dir().join(format!("store_auth_review_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(WorkspaceMetaRecord {
        id: WORKSPACE_META_ID.into(),
        authority: WorkspaceAuthority::Store,
        workspace_id: "ws-store".into(),
        migrated_at: None,
        migration: None,
    })
    .await
    .unwrap();

    let store = DocumentStore::new(repo.clone());
    store
        .put(
            DocWriteOp {
                id: "specs/p-007-demo/impl.md".into(),
                kind: DocumentKind::SpecImpl,
                media_type: DocumentMediaType::Markdown,
                body: "# p-007\n\n## Open Questions\n- Confirm cache TTL?\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            system(),
        )
        .await
        .unwrap();
    store
        .put(
            DocWriteOp {
                id: "specs/p-007-demo/t-001.md".into(),
                kind: DocumentKind::SpecTask,
                media_type: DocumentMediaType::Markdown,
                body: "# t-001: Add cache\n\n## Objectives\n- [ ] Cache reads\n\n## Affected Paths\n- `src/cache.rs`\n\n## Depends On\n- None\n\n## Status\n- [ ] Pending\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            system(),
        )
        .await
        .unwrap();
    let manifest_body = r#"{"tasks":[{"code":"t-001","title":"Add cache","owned_paths":["src/cache.rs"],"depends_on":[],"verify_cmd":null}]}"#;
    store
        .put(
            DocWriteOp {
                id: "specs/p-007-demo/tasks.json".into(),
                kind: DocumentKind::Other,
                media_type: DocumentMediaType::Json,
                body: manifest_body.into(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            system(),
        )
        .await
        .unwrap();

    let sync = Arc::new(MarkdownSync::new(repo.clone(), &tmp));
    let tasks = sync.spec_tasks_auto("p-007-demo").await.unwrap();
    let manifest_text = sync
        .read_doc_text("specs/p-007-demo/tasks.json")
        .await
        .unwrap()
        .expect("manifest in store");
    let manifest = parse_manifest(&manifest_text).unwrap();
    assert!(check_manifest(&manifest, &tasks, |p| sync.safe_owned_path(p)).is_empty());
    assert_eq!(
        sync.spec_dirs_with_prefix("p-007-").await.unwrap(),
        vec!["p-007-demo".to_string()]
    );

    let orchestrator = Arc::new(Orchestrator::new(repo.clone(), sync.clone()));
    let planner = Arc::new(Planner::new(
        repo.clone(),
        Arc::new(MockAgentRunner::default()),
        tmp.clone(),
        PlannerConfig::default(),
    ));
    let intake = IdeaIntake::new(
        repo.clone(),
        orchestrator.clone(),
        planner.clone(),
        tmp.clone(),
    );
    assert_eq!(intake.next_phase().await.unwrap(), "p-008");

    let review = PlanReview::new(
        repo.clone(),
        orchestrator.clone(),
        planner,
        sync.clone(),
        tmp.clone(),
    );
    let gate = BuildGate::new(repo.clone(), orchestrator, sync.clone(), tmp.clone());

    review.mark_reviewed("p-007-demo").await.unwrap();
    assert!(gate.drift("p-007-demo").await.unwrap().is_empty());

    let audits: Vec<AuditRecord> = repo.list().await.unwrap();
    let ready = audits
        .iter()
        .find(|a| a.action == "plan.ready" && a.subject == "p-007-demo")
        .expect("plan.ready audit recorded");
    assert_eq!(ready.details["revisions"]["impl.md"], json!(1));
    assert_eq!(ready.details["revisions"]["t-001.md"], json!(1));

    store
        .put(
            DocWriteOp {
                id: "specs/p-007-demo/t-001.md".into(),
                kind: DocumentKind::SpecTask,
                media_type: DocumentMediaType::Markdown,
                body: "# t-001: Add cache\n\n## Objectives\n- [ ] Cache reads and writes\n\n## Affected Paths\n- `src/cache.rs`\n\n## Depends On\n- None\n\n## Status\n- [ ] Pending\n".into(),
                meta: json!({}),
                expected: ExpectedRevision::Exact(1),
            },
            system(),
        )
        .await
        .unwrap();
    assert_eq!(
        gate.drift("p-007-demo").await.unwrap(),
        vec!["t-001.md".to_string()]
    );
    assert!(!tmp.join("specs").exists());
    let _ = std::fs::remove_dir_all(&tmp);
}
