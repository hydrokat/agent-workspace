#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tandem::foundry::orchestrator::staffing::staff;
use tandem::foundry::store::client::{RemoteDb, acquire_dashboard_lock};
use tandem::foundry::store::live::{FoundryEvent, LiveBridge};
use tandem::foundry::store::models::{Actor, ActorKind, AgentSlot, AuditRecord, SlotRole};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::service::{StoreClient, StoreService};
use tandem::foundry::store::{ChangeAction, ChangeStream, FoundryDb, FoundryDbError, Table, Write};
use tandem::foundry::tui::RemoteRuntime;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("store_cli_{tag}_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn task_doc(title: &str) -> serde_json::Value {
    json!({
        "sprint": "s-1", "code": "t-001", "title": title, "owned_paths": ["src/a.rs"],
        "depends_on": [], "status": "QUEUED", "objectives_done": 0, "objectives_total": 2,
        "progress_pct": 0.0, "retry_count": 0, "review_rounds": 0, "worktree_path": null,
    })
}

async fn next(stream: &mut ChangeStream) -> tandem::foundry::store::Change {
    tokio::time::timeout(Duration::from_secs(10), stream.recv())
        .await
        .expect("no change within 10 s")
        .expect("change stream closed")
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_db_satisfies_the_port_contract() {
    let ws = TempDir::new("contract");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let db = RemoteDb::connect(&ws.0).unwrap();

    let mut changes = db.watch(&[Table::Task]).await.unwrap();
    assert_eq!(db.get(Table::Task, "missing").await.unwrap(), None);

    db.upsert(Table::Task, "s-1/t-001", task_doc("first"))
        .await
        .unwrap();
    let change = next(&mut changes).await;
    assert_eq!(change.action, ChangeAction::Create);
    assert_eq!(change.doc["title"], "first");

    let stored = db.get(Table::Task, "s-1/t-001").await.unwrap().unwrap();
    assert_eq!(stored["title"], "first");
    assert!(stored.get("id").is_none());

    db.upsert(Table::Task, "s-1/t-001", task_doc("second"))
        .await
        .unwrap();
    let change = next(&mut changes).await;
    assert_eq!(change.action, ChangeAction::Update);
    assert_eq!(change.doc["title"], "second");

    let listed = db.list(Table::Task).await.unwrap();
    assert_eq!(listed.len(), 1);

    db.apply(vec![Write::Upsert {
        table: Table::Task,
        id: "s-1/t-002".into(),
        doc: task_doc("batched"),
    }])
    .await
    .unwrap();
    assert_eq!(db.list(Table::Task).await.unwrap().len(), 2);

    db.delete(Table::Task, "s-1/t-001").await.unwrap();
    let _ = next(&mut changes).await;
    let _ = next(&mut changes).await;

    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn second_dashboard_is_refused_and_quitting_leaves_service_running() {
    let ws = TempDir::new("dashboard");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let client = StoreClient::connect(&ws.0).unwrap();

    let runtime = RemoteRuntime::start(&ws.0, client.clone()).await.unwrap();
    let second = acquire_dashboard_lock(&ws.0);
    assert!(matches!(second, Err(FoundryDbError::DatabaseLocked(_))));

    runtime.shutdown().await;
    assert!(client.status().await.is_ok(), "service kept running");

    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn live_bridge_signals_resync_when_service_restarts() {
    let ws = TempDir::new("resync");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let db = Arc::new(RemoteDb::connect(&ws.0).unwrap());
    let bridge = LiveBridge::start(db).await.unwrap();
    let mut events = bridge.subscribe();

    service.request_stop();
    service.wait_for_shutdown().await;

    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("timed out waiting for resync")
        .expect("event bus closed");
    assert!(matches!(event, FoundryEvent::ResyncRequired), "{event:?}");
    bridge.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn separate_processes_never_staff_past_the_agent_limit() {
    let ws = TempDir::new("staffing");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let connect = || Repo::new(Arc::new(RemoteDb::connect(&ws.0).unwrap()));
    let repo = connect();
    let mut state = repo.factory_state().await.unwrap();
    state.max_workers = 3;
    repo.put(state).await.unwrap();

    let mut racers = tokio::task::JoinSet::new();
    for racer in 0..8 {
        let process = connect();
        racers.spawn(async move {
            staff(&process, &format!("t-{racer}"), SlotRole::Coder)
                .await
                .unwrap()
        });
    }
    let staffed: Vec<AgentSlot> = racers.join_all().await.into_iter().flatten().collect();

    assert_eq!(staffed.len(), 3);
    let stored: Vec<AgentSlot> = repo.list().await.unwrap();
    assert_eq!(stored.len(), 3, "one agent per place: {stored:?}");
    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_process_can_write_a_new_record() {
    let ws = TempDir::new("put-new");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let connect = || Repo::new(Arc::new(RemoteDb::connect(&ws.0).unwrap()));
    let claim = |by: u32| AuditRecord {
        id: "attempt-1".into(),
        at: f64::from(by),
        actor: Actor {
            kind: ActorKind::System,
            id: "merge".into(),
        },
        action: "merge.auto_executed".into(),
        subject: "pr-1".into(),
        details: json!({}),
    };

    let mut racers = tokio::task::JoinSet::new();
    for racer in 0..6 {
        let (process, record) = (connect(), claim(racer));
        racers.spawn(async move { process.put_new(record).await.unwrap() });
    }
    let won = racers
        .join_all()
        .await
        .into_iter()
        .filter(|won| *won)
        .count();

    assert_eq!(won, 1);
    assert!(!connect().put_new(claim(9)).await.unwrap());
    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guildmaster_stored_under_the_former_title_is_renamed() {
    let ws = TempDir::new("title");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let client = StoreClient::connect(&ws.0).unwrap();
    let repo = Repo::new(Arc::new(RemoteDb::connect(&ws.0).unwrap()));
    let runtime = RemoteRuntime::start(&ws.0, client.clone()).await.unwrap();
    runtime.shutdown().await;
    repo.update::<AgentSlot>("slot-0", |slot| slot.dwarf_role = "High Thane".into())
        .await
        .unwrap();

    let runtime = RemoteRuntime::start(&ws.0, client).await.unwrap();
    runtime.shutdown().await;

    let master: AgentSlot = repo.get("slot-0").await.unwrap().unwrap();
    assert_eq!(master.dwarf_role, "Guildmaster");
    service.request_stop();
    service.wait_for_shutdown().await;
}
