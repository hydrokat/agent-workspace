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

#[cfg(unix)]
mod real_service {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::time::Duration;

    use tandem::foundry::store::FoundryDbError;
    use tandem::foundry::store::backup::export_documents;
    use tandem::foundry::store::client::RemoteDb;
    use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
    use tandem::foundry::store::models::{
        Actor, ActorKind, DocumentKind, DocumentMediaType, TaskStatus, WORKSPACE_META_ID,
        WorkspaceAuthority, WorkspaceMetaRecord,
    };
    use tandem::foundry::store::repo::Repo;
    use tandem::foundry::store::service::{StoreClient, StoreService, ensure_service_running_with};
    use tandem::foundry::store::sync::{MarkdownSync, Section, WriteBack};
    use tandem::knowledge::notes::add_note;
    use tandem::planning::StoreDocuments;
    use tandem::planning::specs::{new_phase, new_task};
    use tandem::planning::sprints::create_sprint;

    fn actor(id: &str) -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: id.to_string(),
        }
    }

    fn tandem_bin() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_tandem"))
    }

    fn spawn_real_service(ws: &Path) -> Result<(), FoundryDbError> {
        Command::new(tandem_bin())
            .args(["store", "serve", "--root"])
            .arg(ws)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }

    fn spawn_child_service(ws: &Path) -> Child {
        Command::new(tandem_bin())
            .args(["store", "serve", "--root"])
            .arg(ws)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tandem store serve")
    }

    async fn wait_for_service(ws: &Path, child: &mut Child) -> StoreClient {
        for _ in 0..200 {
            if let Some(status) = child.try_wait().unwrap() {
                let mut err = String::new();
                if let Some(mut s) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut s, &mut err);
                }
                panic!("store service exited early ({status}): {err}");
            }
            if let Ok(client) = StoreClient::connect(ws)
                && client.status().await.is_ok()
            {
                return client;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("store service did not become ready");
    }

    fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    if rel.ends_with(".tandem-export.json") {
                        continue;
                    }
                    out.insert(rel, std::fs::read(&p).unwrap());
                }
            }
        }
        out
    }

    async fn export_snapshot<D: tandem::foundry::store::FoundryDb>(
        repo: &Repo<D>,
        dir: &Path,
    ) -> BTreeMap<String, Vec<u8>> {
        export_documents(repo, dir, true).await.unwrap();
        snapshot_tree(dir)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mode_switch_preserves_full_export_across_running_stopped_and_killed_service() {
        let ws = super::temp_dir("real-service");
        let export_a = ws.join("exports/a");
        let export_b = ws.join("exports/b");
        let export_c = ws.join("exports/c");
        let export_d = ws.join("exports/d");

        let service = StoreService::start(&ws, Duration::from_secs(60))
            .await
            .unwrap();
        let client = StoreClient::connect(&ws).unwrap();
        let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
        repo.put(WorkspaceMetaRecord {
            id: WORKSPACE_META_ID.into(),
            authority: WorkspaceAuthority::Store,
            workspace_id: "ws-switch".into(),
            migrated_at: None,
            migration: None,
        })
        .await
        .unwrap();

        let doc_store = DocumentStore::new(repo.clone());
        let docs = StoreDocuments::new(doc_store.clone(), actor("tandem-mode"));
        let (phase_dir, _) = new_phase(
            &docs,
            "app",
            false,
            "Switch Phase",
            "feature/switch",
            "trunk",
            None,
            None,
            Some("not under test"),
        )
        .await
        .unwrap();
        let (_, task_id, _) = new_task(&docs, &phase_dir, "Persist state", "New Feature", &[], &[])
            .await
            .unwrap();
        let _sprint = create_sprint(&docs, "switch", "Switch", "2026-12-01", "2026-12-15", 10.0)
            .await
            .unwrap();
        add_note(
            &doc_store,
            &repo,
            "guidelines",
            "switch-note",
            "Switch Note",
            Some("# Switch Note\n\n- Keep exports identical.\n"),
            actor("tandem-mode"),
        )
        .await
        .unwrap();
        let snap_a = export_snapshot(&repo, &export_a).await;
        assert!(snap_a.contains_key(&format!("specs/{phase_dir}/{task_id}.md")));

        let foundry_client = StoreClient::connect(&ws).unwrap();
        let foundry_repo = Repo::new(Arc::new(RemoteDb::from_client(foundry_client)));
        let sync = MarkdownSync::new(foundry_repo.clone(), &ws);
        assert!(sync.is_store_authority().await.unwrap());
        sync.sync_all().await.unwrap();
        sync.write_back_checklist_and_status(WriteBack {
            spec: phase_dir.clone(),
            task: task_id.clone(),
            ticks: vec![(Section::Objectives, 0)],
            status: Some(TaskStatus::Coding),
        })
        .await
        .unwrap();
        let snap_b = export_snapshot(&repo, &export_b).await;
        let task_key = format!("specs/{phase_dir}/{task_id}.md");
        assert_ne!(snap_a[&task_key], snap_b[&task_key]);
        for (k, v) in &snap_a {
            if k != &task_key && k != &format!("specs/{phase_dir}/impl.md") {
                assert_eq!(v, &snap_b[k], "unexpected change to {k} while running");
            }
        }

        let writer_a = DocumentStore::new(repo.clone());
        let writer_b = DocumentStore::new(foundry_repo.clone());
        let current = writer_a.get(&task_key).await.unwrap().unwrap();
        let (res_a, res_b) = tokio::join!(
            writer_a.put(
                DocWriteOp {
                    id: task_key.clone(),
                    kind: DocumentKind::SpecTask,
                    media_type: DocumentMediaType::Markdown,
                    body: format!("{}\n- Winner A\n", current.body),
                    meta: serde_json::json!({}),
                    expected: ExpectedRevision::Exact(current.revision),
                },
                actor("tandem-mode"),
            ),
            writer_b.put(
                DocWriteOp {
                    id: task_key.clone(),
                    kind: DocumentKind::SpecTask,
                    media_type: DocumentMediaType::Markdown,
                    body: format!("{}\n- Winner B\n", current.body),
                    meta: serde_json::json!({}),
                    expected: ExpectedRevision::Exact(current.revision),
                },
                actor("foundry"),
            ),
        );
        assert_eq!(
            [res_a.is_ok(), res_b.is_ok()]
                .into_iter()
                .filter(|ok| *ok)
                .count(),
            1,
            "exactly one concurrent writer must win"
        );
        let snap_after_race = export_snapshot(&repo, &export_b).await;

        service.request_stop();
        service.wait_for_shutdown().await;
        let reopened = StoreService::start(&ws, Duration::from_secs(60))
            .await
            .unwrap();
        let reopened_repo = Repo::new(Arc::new(RemoteDb::from_client(
            StoreClient::connect(&ws).unwrap(),
        )));
        let snap_c = export_snapshot(&reopened_repo, &export_c).await;
        assert_eq!(
            snap_after_race, snap_c,
            "export must match after clean stop"
        );
        reopened.request_stop();
        reopened.wait_for_shutdown().await;

        let mut child = spawn_child_service(&ws);
        let _ = wait_for_service(&ws, &mut child).await;
        child.kill().expect("SIGKILL child store service");
        let _ = child.wait();
        let recovered_client =
            ensure_service_running_with(&ws, env!("CARGO_PKG_VERSION"), spawn_real_service)
                .await
                .unwrap();
        let recovered_repo = Repo::new(Arc::new(RemoteDb::from_client(recovered_client.clone())));
        let snap_d = export_snapshot(&recovered_repo, &export_d).await;
        assert_eq!(snap_after_race, snap_d, "export must match after SIGKILL");
        let _ = recovered_client.stop().await;

        let _ = std::fs::remove_dir_all(&ws);
    }
}
