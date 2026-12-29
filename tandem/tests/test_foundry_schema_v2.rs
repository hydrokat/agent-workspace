//! Schema v2: the delivery loop's statuses, slot roles, question severity, and the
//! token ledger, review cycle, deploy run and idea tables, migrated in place.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tandem::foundry::store::live::{FoundryEvent, LiveBridge};
use tandem::foundry::store::migrate::{
    SCHEMA_VERSION, SchemaUpgrade, upgrade_schema, v2_task_status,
};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, FoundryDb, SurrealKvDb, Table, Write};

const FIXTURE: &str = include_str!("fixtures/foundry/v1_33_store.json");

fn table(name: &str) -> Table {
    Table::ALL
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("unknown table {name}"))
}

async fn v1_store() -> FakeFoundryDb {
    let db = FakeFoundryDb::new();
    let fixture: BTreeMap<String, BTreeMap<String, Value>> = serde_json::from_str(FIXTURE).unwrap();
    for (name, records) in fixture {
        for (id, doc) in records {
            db.upsert(table(&name), &id, doc).await.unwrap();
        }
    }
    db
}

async fn dump<D: FoundryDb>(db: &D) -> BTreeMap<(String, String), Value> {
    let mut all = BTreeMap::new();
    for t in Table::ALL {
        for (id, doc) in db.list(t).await.unwrap() {
            all.insert((t.name().to_string(), id), doc);
        }
    }
    all
}

fn status_of(all: &BTreeMap<(String, String), Value>, table: &str, id: &str, field: &str) -> Value {
    all[&(table.to_string(), id.to_string())][field].clone()
}

#[test]
fn every_old_task_status_maps_as_planned() {
    assert_eq!(v2_task_status("PENDING", None), Some("QUEUED"));
    assert_eq!(v2_task_status("IN_PROGRESS", None), Some("CODING"));
    assert_eq!(v2_task_status("BLOCKED", None), Some("BLOCKED_USER"));
    assert_eq!(v2_task_status("DONE", Some("OPEN")), Some("PR_OPEN"));
    assert_eq!(v2_task_status("DONE", Some("MERGED")), Some("MERGED"));
    assert_eq!(v2_task_status("DONE", Some("CLOSED")), Some("CODING"));
    assert_eq!(v2_task_status("DONE", None), Some("CODING"));
    assert_eq!(v2_task_status("MERGED", None), Some("MERGED"));
    assert_eq!(v2_task_status("FAILED", Some("OPEN")), Some("FAILED"));
    for v2 in [
        "QUEUED",
        "CODING",
        "PR_OPEN",
        "IN_REVIEW",
        "REMEDIATING",
        "WAITING_CI",
        "MERGE_READY",
        "BLOCKED_USER",
    ] {
        assert_eq!(v2_task_status(v2, None), Some(v2), "{v2} is already v2");
    }
    assert_eq!(v2_task_status("HACKED", None), None);
}

#[tokio::test]
async fn a_v1_33_store_migrates_with_every_record_kept() {
    let db = v1_store().await;
    let before = dump(&db).await;

    let upgrade = upgrade_schema(&db, 100.0).await.unwrap();
    assert_eq!(
        upgrade,
        SchemaUpgrade::Migrated {
            from: 1,
            tasks: 8,
            slots: 6
        }
    );
    let after = dump(&db).await;

    for ((name, id), old) in &before {
        let new = after
            .get(&(name.clone(), id.clone()))
            .unwrap_or_else(|| panic!("{name}:{id} lost"));
        let mut old = old.clone();
        let mut new = new.clone();
        if name == "task" {
            old.as_object_mut().unwrap().remove("status");
            new.as_object_mut().unwrap().remove("status");
        }
        if name == "agent_slot" {
            new.as_object_mut().unwrap().remove("role");
        }
        assert_eq!(old, new, "{name}:{id} changed beyond its status and role");
    }
    let added: Vec<_> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(added.len(), 3, "{added:?}");
    assert!(
        added
            .iter()
            .any(|(t, id)| t == "schema_version" && id == "main")
    );
    assert!(
        added
            .iter()
            .any(|(t, id)| t == "workspace_meta" && id == "main")
    );
    assert!(added.iter().any(|(t, _)| t == "audit_log"));

    for (task, expected) in [
        ("t-001", "QUEUED"),
        ("t-002", "CODING"),
        ("t-003", "BLOCKED_USER"),
        ("t-004", "PR_OPEN"),
        ("t-005", "CODING"),
        ("t-006", "MERGED"),
        ("t-007", "FAILED"),
        ("t-008", "CODING"),
    ] {
        let id = format!("p-001-demo/{task}");
        assert_eq!(
            status_of(&after, "task", &id, "status"),
            json!(expected),
            "{task}"
        );
    }
    for (slot, role) in [
        ("slot-0", Value::Null),
        ("slot-1", json!("CODER")),
        ("slot-2", json!("PLANNER")),
        ("slot-3", json!("REVIEWER")),
        ("slot-4", json!("INTEGRATOR")),
        ("slot-5", json!("CODER")),
    ] {
        let doc = &after[&("agent_slot".to_string(), slot.to_string())];
        assert_eq!(
            doc.get("role").cloned().unwrap_or(Value::Null),
            role,
            "{slot}"
        );
    }

    let repo = Repo::new(Arc::new(db));
    assert_eq!(repo.schema_version().await.unwrap(), SCHEMA_VERSION);
    assert_eq!(repo.list::<TaskRecord>().await.unwrap().len(), 8);
    assert_eq!(repo.list::<AgentSlot>().await.unwrap().len(), 6);
    assert_eq!(repo.list::<QuestionRecord>().await.unwrap().len(), 2);
    assert_eq!(repo.list::<PullRequestRecord>().await.unwrap().len(), 3);
    let audit = repo
        .list::<AuditRecord>()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.action == "schema.migrate")
        .expect("the migration is audited");
    assert_eq!(audit.details["from"], json!(1));
    assert_eq!(audit.details["to"], json!(SCHEMA_VERSION));
    assert_eq!(audit.actor.kind, ActorKind::System);
}

#[tokio::test]
async fn running_the_migration_twice_changes_nothing() {
    let db = v1_store().await;
    upgrade_schema(&db, 100.0).await.unwrap();
    let once = dump(&db).await;
    assert_eq!(
        upgrade_schema(&db, 200.0).await.unwrap(),
        SchemaUpgrade::Current
    );
    assert_eq!(dump(&db).await, once);
}

#[tokio::test]
async fn an_empty_store_is_stamped_without_an_audit_row() {
    let db = FakeFoundryDb::new();
    assert_eq!(
        upgrade_schema(&db, 1.0).await.unwrap(),
        SchemaUpgrade::Fresh
    );
    let all = dump(&db).await;
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(
        all[&("schema_version".to_string(), "main".to_string())]["version"],
        json!(SCHEMA_VERSION)
    );
    assert_eq!(
        all[&("workspace_meta".to_string(), "main".to_string())]["authority"],
        json!("files")
    );
}

#[tokio::test]
async fn a_failure_part_way_leaves_version_1_intact() {
    let db = v1_store().await;
    db.upsert(
        Table::Task,
        "p-001-demo/t-999",
        json!({"code": "t-999", "title": "x", "owned_paths": [], "depends_on": [], "status": "HACKED",
               "objectives_done": 0, "objectives_total": 0, "progress_pct": 0.0, "retry_count": 0, "review_rounds": 0}),
    )
    .await
    .unwrap();
    let before = dump(&db).await;
    let error = upgrade_schema(&db, 100.0).await.unwrap_err();
    assert!(error.to_string().contains("HACKED"), "{error}");
    assert_eq!(dump(&db).await, before, "nothing was written");
}

#[tokio::test]
async fn a_batch_write_is_all_or_nothing_in_the_fake() {
    let db = FakeFoundryDb::new();
    let result = db
        .apply(vec![
            Write::Upsert {
                table: Table::Idea,
                id: "i-1".into(),
                doc: json!({"title": "kept?"}),
            },
            Write::Upsert {
                table: Table::Idea,
                id: "bad\u{7}id".into(),
                doc: json!({}),
            },
        ])
        .await;
    assert!(result.is_err());
    assert!(db.list(Table::Idea).await.unwrap().is_empty());
}

fn temp_factory(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("schema_v2_{tag}_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn task_doc(status: &str) -> Value {
    json!({"code": "t-1", "title": "x", "owned_paths": [], "depends_on": [], "status": status,
           "objectives_done": 0, "objectives_total": 0, "progress_pct": 0.0, "retry_count": 0, "review_rounds": 0})
}

#[tokio::test]
async fn the_real_store_opens_at_version_2_and_refuses_unknown_statuses() {
    let dir = temp_factory("assert");
    let db = SurrealKvDb::open(&dir).await.unwrap();
    let repo = Repo::new(Arc::new(db));
    assert_eq!(repo.schema_version().await.unwrap(), SCHEMA_VERSION);

    let db = repo.db();
    assert!(
        db.upsert(Table::Task, "t-ok", task_doc("QUEUED"))
            .await
            .is_ok()
    );
    for (table, doc) in [
        (Table::Task, task_doc("HACKED")),
        (Table::Task, task_doc("PENDING")),
        (
            Table::FactoryState,
            json!({"status": "HACKED", "max_workers": 5, "preempt_stack": []}),
        ),
        (
            Table::DeployRun,
            json!({"sprint": "s", "status": "HACKED", "started_at": 1.0}),
        ),
        (
            Table::ReviewCycle,
            json!({"task": "t", "pull_request": "p", "head_sha": "a", "round": 1, "verdict": "HACKED", "blocking_issues": 0, "at": 1.0}),
        ),
        (
            Table::Idea,
            json!({"title": "t", "text": "x", "status": "HACKED", "options": [], "actor": {"kind": "user", "id": "me"}, "created_at": 1.0}),
        ),
    ] {
        assert!(
            db.upsert(table, "x-1", doc.clone()).await.is_err(),
            "{} accepted {doc}",
            table.name()
        );
    }
    let slot = json!({"slot_index": 9, "dwarf_name": "A", "dwarf_role": "B", "tech_role": "planner", "status": "ERROR",
                      "role": "HACKED", "room": "pub", "pos_x": 0, "pos_y": 0, "activity": "", "mood": "upbeat", "prs_merged": 0});
    assert!(
        db.upsert(Table::AgentSlot, "slot-9", slot.clone())
            .await
            .is_err()
    );
    let mut fine = slot;
    fine["role"] = json!("PLANNER");
    assert!(
        db.upsert(Table::AgentSlot, "slot-9", fine).await.is_ok(),
        "ERROR is a slot status now"
    );
    drop(repo);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_failed_statement_rolls_back_the_whole_batch_in_the_real_store() {
    let dir = temp_factory("tx");
    let db = SurrealKvDb::open(&dir).await.unwrap();
    let result = db
        .apply(vec![
            Write::Upsert {
                table: Table::Task,
                id: "t-a".into(),
                doc: task_doc("QUEUED"),
            },
            Write::Upsert {
                table: Table::Task,
                id: "t-b".into(),
                doc: task_doc("HACKED"),
            },
        ])
        .await;
    assert!(result.is_err());
    assert!(
        db.get(Table::Task, "t-a").await.unwrap().is_none(),
        "the first write was rolled back"
    );

    db.apply(vec![
        Write::Upsert {
            table: Table::Task,
            id: "t-a".into(),
            doc: task_doc("QUEUED"),
        },
        Write::Delete {
            table: Table::Task,
            id: "t-a".into(),
        },
        Write::Upsert {
            table: Table::Task,
            id: "t-c".into(),
            doc: task_doc("MERGED"),
        },
    ])
    .await
    .unwrap();
    assert!(db.get(Table::Task, "t-a").await.unwrap().is_none());
    assert!(db.get(Table::Task, "t-c").await.unwrap().is_some());
    db.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

fn ledger(
    id: &str,
    sprint: Option<&str>,
    at: f64,
    input: u64,
    output: u64,
    cost: f64,
) -> TokenLedgerRecord {
    TokenLedgerRecord {
        id: id.into(),
        run: Some("run-1".into()),
        task: None,
        sprint: sprint.map(String::from),
        slot: Some(1),
        model: "claude-sonnet-5-5".into(),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: 10,
        cache_write_tokens: 1,
        cost_usd: cost,
        at,
        route: None,
        cost_source: None,
        price_checked_on: None,
    }
}

async fn check_ledger<D: FoundryDb>(repo: Repo<D>) {
    let empty = repo.ledger_totals(Some("s-1"), 0.0).await.unwrap();
    assert_eq!(empty.all_time.total_tokens(), 0);
    repo.put(ledger("l-1", Some("s-1"), 10.0, 100, 50, 0.5))
        .await
        .unwrap();
    repo.put(ledger("l-2", Some("s-1"), 20.0, 200, 25, 0.25))
        .await
        .unwrap();
    repo.put(ledger("l-3", Some("s-2"), 30.0, 1000, 0, 1.0))
        .await
        .unwrap();
    repo.put(ledger("l-4", None, 40.0, 7, 3, 0.0))
        .await
        .unwrap();

    let totals = repo.ledger_totals(Some("s-1"), 25.0).await.unwrap();
    assert_eq!(
        (totals.sprint.input_tokens, totals.sprint.output_tokens),
        (300, 75)
    );
    assert_eq!(totals.sprint.cache_read_tokens, 20);
    assert!((totals.sprint.cost_usd - 0.75).abs() < 1e-9);
    assert_eq!(
        totals.session.total_tokens(),
        1000 + 10 + 1 + 7 + 3 + 10 + 1
    );
    assert_eq!(totals.all_time.input_tokens, 1307);
    assert_eq!(
        repo.ledger_totals(None, 0.0)
            .await
            .unwrap()
            .sprint
            .total_tokens(),
        0
    );
}

#[tokio::test]
async fn ledger_totals_are_summed_per_sprint_session_and_all_time() {
    check_ledger(Repo::new(Arc::new(FakeFoundryDb::new()))).await;
    let dir = temp_factory("ledger");
    let repo = Repo::new(Arc::new(SurrealKvDb::open(&dir).await.unwrap()));
    check_ledger(repo).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_live_bridge_publishes_the_four_new_tables() {
    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db.clone());
    let bridge = LiveBridge::start(db.clone()).await.unwrap();
    let mut events = bridge.subscribe();

    repo.put(ledger("l-1", Some("s-1"), 1.0, 1, 1, 0.0))
        .await
        .unwrap();
    repo.put(ReviewCycleRecord {
        id: "rc-1".into(),
        task: "p-1/t-1".into(),
        pull_request: "pr-1".into(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
        round: 1,
        verdict: ReviewVerdict::ChangesRequested,
        blocking_issues: 2,
        summary: Some("two issues".into()),
        reviewer_slot: Some(3),
        at: 2.0,
    })
    .await
    .unwrap();
    repo.put(DeployRunRecord {
        id: "dr-1".into(),
        sprint: "s-1".into(),
        status: DeployStatus::Deploying,
        workflow: Some("deploy-staging.yml".into()),
        external_run_id: None,
        health_url: None,
        http_status: None,
        version: None,
        error_log: None,
        started_at: 3.0,
        finished_at: None,
    })
    .await
    .unwrap();
    repo.put(IdeaRecord {
        id: "i-1".into(),
        title: "Dark mode".into(),
        text: "Add a dark theme".into(),
        status: IdeaStatus::Inbox,
        feasibility_path: None,
        verdict: None,
        effort: None,
        risks: Vec::new(),
        options: Vec::new(),
        chosen_option: None,
        spec: None,
        actor: Actor {
            kind: ActorKind::User,
            id: "me".into(),
        },
        created_at: 4.0,
        sprint: None,
        task_ids: Vec::new(),
        comments: Vec::new(),
    })
    .await
    .unwrap();

    let mut seen = Vec::new();
    while seen.len() < 4 {
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("an event in time")
            .expect("the bridge is running");
        match event {
            FoundryEvent::LedgerUpdated(r) => seen.push(format!("ledger:{}", r.id)),
            FoundryEvent::ReviewCycleUpdated(r) => seen.push(format!("review:{}", r.id)),
            FoundryEvent::DeployRunUpdated(r) => seen.push(format!("deploy:{}", r.id)),
            FoundryEvent::IdeaUpdated(r) => seen.push(format!("idea:{}", r.id)),
            other => panic!("unexpected {other:?}"),
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        ["deploy:dr-1", "idea:i-1", "ledger:l-1", "review:rc-1"]
    );
    bridge.shutdown().await;
}

#[tokio::test]
async fn secrets_in_free_text_of_the_new_tables_are_scrubbed() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let secret = "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    repo.put(IdeaRecord {
        id: "i-1".into(),
        title: "t".into(),
        text: format!("use {secret}"),
        status: IdeaStatus::Inbox,
        feasibility_path: None,
        verdict: None,
        effort: None,
        risks: Vec::new(),
        options: vec![secret.to_string()],
        chosen_option: None,
        spec: None,
        actor: Actor {
            kind: ActorKind::User,
            id: "me".into(),
        },
        created_at: 1.0,
        sprint: None,
        task_ids: Vec::new(),
        comments: Vec::new(),
    })
    .await
    .unwrap();
    let idea: IdeaRecord = repo.get("i-1").await.unwrap().unwrap();
    assert!(
        !idea.text.contains(secret) && !idea.options[0].contains(secret),
        "{idea:?}"
    );

    let mut cost = ledger("l-1", None, 1.0, 1, 1, f64::NAN);
    assert!(
        repo.put(cost.clone()).await.is_err(),
        "non-finite cost is refused"
    );
    cost.cost_usd = 0.1;
    cost.at = f64::INFINITY;
    assert!(repo.put(cost).await.is_err(), "non-finite time is refused");
}
