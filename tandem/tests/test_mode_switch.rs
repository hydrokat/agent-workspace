use std::fs;
use std::sync::Arc;

use tandem::factory::approval::Caller;
use tandem::factory::model::Run;
use tandem::factory::store::FactoryStore;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{
    Actor, ActorKind, DocumentKind, DocumentMediaType, TaskStatus,
};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::{MarkdownSync, Section, WriteBack};
use tandem::foundry::store::{FakeFoundryDb, FoundryDb};
use tandem::knowledge::notes::add_note;
use tandem::planning::StoreDocuments;
use tandem::planning::import::export_specs_to_store;
use tandem::planning::specs::{new_phase, new_task};
use tandem::planning::sprints::create_sprint;
use tandem::sources::planning::PlanningText;
use tandem::sources::specs::Phase;

fn agent(name: &str) -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: name.to_string(),
    }
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tandem-mode-switch-{label}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

async fn stored_phases<D: FoundryDb>(store: &DocumentStore<D>) -> Vec<Phase> {
    let docs = store.list_prefix("specs/", false).await.unwrap();
    PlanningText::from_documents(docs.into_iter().map(|d| (d.id, d.body)))
        .view()
        .phases
}

#[tokio::test]
async fn tandem_foundry_and_factory_share_one_store_and_detect_conflicts() {
    let workspace = temp_dir("shared");
    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db);
    let doc_store = DocumentStore::new(repo.clone());
    let docs = StoreDocuments::new(doc_store.clone(), agent("tandem-mode"));

    let (phase_dir, _) = new_phase(
        &docs,
        "demo",
        false,
        "Shared Phase",
        "feature/shared",
        "trunk",
        None,
        None,
        Some("not under test"),
    )
    .await
    .unwrap();
    let (_, task_id, _) = new_task(&docs, &phase_dir, "First task", "New Feature", &[], &[])
        .await
        .unwrap();
    let _sprint = create_sprint(&docs, "shared", "Shared", "2026-12-01", "2026-12-15", 10.0)
        .await
        .unwrap();
    add_note(
        &doc_store,
        &repo,
        "guidelines",
        "shared-rule",
        "Shared Rule",
        Some("# Shared Rule\n\n- Always verify store revisions.\n"),
        agent("tandem-mode"),
    )
    .await
    .unwrap();

    let sync = MarkdownSync::new(repo.clone(), workspace.clone());
    let new_rev = sync
        .write_back_to_store(
            &WriteBack {
                spec: phase_dir.clone(),
                task: task_id.clone(),
                ticks: vec![(Section::Objectives, 0)],
                status: Some(TaskStatus::Coding),
            },
            agent("foundry"),
        )
        .await
        .unwrap();
    assert!(new_rev >= 2);

    let phases = stored_phases(&doc_store).await;
    assert_eq!(phases.len(), 1);
    let found_task = phases[0].tasks.iter().find(|t| t.id == task_id).unwrap();
    assert_eq!(found_task.status, "In Progress");

    let task_doc_id = format!("specs/{phase_dir}/{task_id}.md");
    let conflict = doc_store
        .put(
            DocWriteOp {
                id: task_doc_id,
                kind: DocumentKind::SpecTask,
                media_type: DocumentMediaType::Markdown,
                body: "# Stale overwrite\n".to_string(),
                meta: serde_json::json!({}),
                expected: ExpectedRevision::Exact(1),
            },
            agent("other-mode"),
        )
        .await;
    assert!(conflict.is_err(), "stale revision write must be rejected");

    let factory_store = FactoryStore::new(&workspace);
    let run_id = "r-abcd1234";
    let run: Run = serde_json::from_value(serde_json::json!({
        "id": run_id,
        "idea": "idea-1",
        "workflow": "default-delivery",
        "workflow_version": "1",
        "workflow_sha256": "abc",
        "target": "demo",
        "branch": "feature/handoff",
        "state": "review",
        "created": 1.0,
        "updated": 1.0
    }))
    .unwrap();
    let run_dir = factory_store.run_dir(run_id);
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(run_dir.join("run.json"), serde_json::to_vec(&run).unwrap()).unwrap();
    let specs_artifact = factory_store
        .run_dir(run_id)
        .join("artifacts")
        .join("specs");
    fs::create_dir_all(&specs_artifact).unwrap();
    fs::write(
        specs_artifact.join("impl.md"),
        "# Hand-off Phase\n\n## Tasks\n- [ ] t-001: Handed off\n",
    )
    .unwrap();
    fs::write(
        specs_artifact.join("t-001.md"),
        "# t-001: Handed off\n\n## Status\n- [ ] Pending\n",
    )
    .unwrap();

    let user_caller = Caller::cli(true, &|_| None, &|_| None);
    let exported = export_specs_to_store(
        &factory_store,
        &workspace,
        run_id,
        &user_caller,
        &doc_store,
        agent("factory"),
    )
    .await
    .unwrap();
    assert!(
        exported.phase_dir.starts_with("p-002-"),
        "expected next phase number after p-001, got {}",
        exported.phase_dir
    );

    let after_handoff = stored_phases(&doc_store).await;
    assert_eq!(after_handoff.len(), 2);

    let _ = fs::remove_dir_all(&workspace);
}
