use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::json;
use tandem::factory::redact::RedactContext;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::{KB_CACHE_MAX_ENTRIES, KB_CACHE_TTL_SECS, Repo};
use tandem::foundry::store::{
    ChangeAction, ChangeStream, FakeFoundryDb, FoundryDb, FoundryDbError, SCHEMA, SurrealKvDb,
    Table,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("foundry-db-{}", uuid::Uuid::new_v4()));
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

async fn port_contract<D: FoundryDb>(db: &D) {
    let mut changes = db.watch(&[Table::Task]).await.unwrap();

    assert_eq!(db.get(Table::Task, "missing").await.unwrap(), None);
    db.upsert(Table::Task, "s-1/t-001", task_doc("first"))
        .await
        .unwrap();
    let change = next(&mut changes).await;
    assert_eq!(change.action, ChangeAction::Create);
    assert_eq!(
        (change.table, change.id.as_str()),
        (Table::Task, "s-1/t-001")
    );
    assert_eq!(change.doc["title"], "first");

    let stored = db.get(Table::Task, "s-1/t-001").await.unwrap().unwrap();
    assert_eq!(stored["title"], "first");
    assert!(stored.get("id").is_none());
    assert!(stored.get("worktree_path").is_none());

    db.upsert(Table::Task, "s-1/t-001", task_doc("second"))
        .await
        .unwrap();
    let change = next(&mut changes).await;
    assert_eq!(change.action, ChangeAction::Update);
    assert_eq!(change.doc["title"], "second");

    let listed = db.list(Table::Task).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "s-1/t-001");

    db.delete(Table::Task, "s-1/t-001").await.unwrap();
    assert_eq!(next(&mut changes).await.action, ChangeAction::Delete);
    assert!(db.list(Table::Task).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_db_satisfies_the_port_contract() {
    port_contract(&FakeFoundryDb::new()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn surrealkv_db_satisfies_the_port_contract() {
    let dir = TempDir::new();
    let db = SurrealKvDb::open(&dir.0).await.unwrap();
    port_contract(&db).await;
    db.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn surrealkv_db_keeps_records_across_reopen() {
    let dir = TempDir::new();
    let db = SurrealKvDb::open(&dir.0).await.unwrap();
    db.upsert(Table::Task, "s-1/t-001", task_doc("durable"))
        .await
        .unwrap();
    db.close().await;

    let db = SurrealKvDb::open(&dir.0).await.unwrap();
    let stored = db.get(Table::Task, "s-1/t-001").await.unwrap().unwrap();
    assert_eq!(stored["title"], "durable");
    db.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn second_writer_returns_locked_error() {
    let dir = TempDir::new();
    let first = SurrealKvDb::open(&dir.0).await.unwrap();
    let second = SurrealKvDb::open(&dir.0).await;
    assert!(matches!(second, Err(FoundryDbError::DatabaseLocked(_))));
    first.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn symlinked_database_paths_are_refused() {
    for name in ["state.db", "state.db.lock"] {
        let dir = TempDir::new();
        let outside = TempDir::new();
        std::os::unix::fs::symlink(outside.0.join("target"), dir.0.join(name)).unwrap();
        let opened = SurrealKvDb::open(&dir.0).await;
        assert!(matches!(opened, Err(FoundryDbError::Symlink(_))), "{name}");
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "u-1".into(),
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    }
}

fn question(id: &str, prompt: &str) -> QuestionRecord {
    QuestionRecord {
        severity: None,
        id: id.into(),
        sprint: Some("s-1".into()),
        task: None,
        kind: QuestionKind::Decision,
        prompt: prompt.into(),
        options: vec!["a".into(), "b".into()],
        answer: None,
        kb_checked_paths: vec!["knowledgebase/x.md".into()],
        kb_vagueness_reason: None,
        status: QuestionStatus::Pending,
        actor: agent(),
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    }
}

fn message(id: &str, to_slot: u32, created_at: f64) -> AgentMessageRecord {
    AgentMessageRecord {
        id: id.into(),
        from_slot: None,
        to_slot,
        sprint: None,
        task: None,
        kind: MessageKind::Summon,
        payload: json!({"note": "come", "nested": {"n": 1, "none": null}}),
        status: MessageStatus::Unread,
        created_at,
    }
}

fn worker_run(id: &str, sprint: &str, tokens: u64, cost: f64) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        task: "t-001".into(),
        sprint: Some(sprint.into()),
        runner_type: RunnerType::LocalWorktree,
        external_run_id: None,
        status: "running".into(),
        tokens_used: tokens,
        cost_usd: cost,
        log_path: None,
        failure_kind: None,
        route: None,
        cost_source: None,
    }
}

fn clocked<D: FoundryDb>(db: D) -> (Repo<D>, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(1_000));
    let clock = now.clone();
    let repo =
        Repo::new(Arc::new(db)).with_clock(Arc::new(move || clock.load(Ordering::SeqCst) as f64));
    (repo, now)
}

#[test]
fn schema_defines_every_table_as_schemafull() {
    for table in Table::ALL {
        let statement = format!("DEFINE TABLE OVERWRITE {} SCHEMAFULL;", table.name());
        assert!(SCHEMA.contains(&statement), "{statement}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_record_type_round_trips_through_the_schema() {
    let dir = TempDir::new();
    let repo = Repo::new(Arc::new(SurrealKvDb::open(&dir.0).await.unwrap()));

    let mut state = repo.factory_state().await.unwrap();
    assert_eq!((state.status, state.max_workers), (FactoryStatus::Idle, 5));
    state.current_sprint = Some("s-1".into());
    repo.put(state.clone()).await.unwrap();
    assert_eq!(repo.factory_state().await.unwrap(), state);

    macro_rules! round_trip {
        ($record:expr) => {{
            let record = $record;
            repo.put(record.clone()).await.unwrap();
            assert_eq!(repo.get(&record.id).await.unwrap(), Some(record));
        }};
    }

    let spec = SpecRecord {
        id: "p-001".into(),
        file_path: "specs/p-001/impl.md".into(),
        content_hash: "ab".repeat(32),
        status: "open".into(),
        progress_pct: 0.0,
        is_hotfix: false,
        staging_url: None,
        synced_at: 10.5,
    };
    round_trip!(spec.clone());
    round_trip!(SprintRecord {
        id: "s-001".into(),
        file_path: "sprints/s-001/sprint.md".into(),
        content_hash: "cd".repeat(32),
        status: "planned".into(),
        progress_pct: 100.0,
        is_hotfix: true,
        staging_url: Some("https://staging.example.test".into()),
        synced_at: 11.0,
    });
    round_trip!(TaskRecord {
        id: "p-001/t-001".into(),
        spec: Some("p-001".into()),
        sprint: None,
        code: "t-001".into(),
        title: "Do it".into(),
        file_path: Some("specs/p-001/t-001.md".into()),
        content_hash: Some("ef".repeat(32)),
        owned_paths: vec!["src/a.rs".into()],
        depends_on: vec![],
        verify_cmd: Some("cargo test".into()),
        status: TaskStatus::Coding,
        objectives_done: 1,
        objectives_total: 4,
        progress_pct: 25.0,
        worktree_path: None,
        branch_name: Some("foundry/x".into()),
        retry_count: 2,
        review_rounds: 1,
        repo_id: None,
        room_id: None,
        assignee: None,
    });
    round_trip!(question("q-1", "which?"));
    round_trip!(AgentSlot {
        role: None,
        id: "slot-1".into(),
        slot_index: 1,
        dwarf_name: "Urist".into(),
        dwarf_role: "Mason".into(),
        tech_role: "backend".into(),
        status: SlotStatus::IdlePub,
        current_task: None,
        pid: Some(42),
        heartbeat_at: Some(1.5),
        room: "pub".into(),
        pos_x: -3,
        pos_y: 7,
        activity: "drinking".into(),
        mood: "content".into(),
        last_task: None,
        prs_merged: 0,
        repo_id: None,
        cli: None,
        model: None,
        tools: Vec::new(),
        bubble: None,
        convo_log: Vec::new(),
        idle_since: None,
        despawned_at: None,
    });
    round_trip!(worker_run("run-1", "s-1", 10, 0.25));
    round_trip!(PullRequestRecord {
        id: "pr-1".into(),
        task: Some("p-001/t-001".into()),
        provider: VcsProvider::Gitlab,
        pr_number: 7,
        url: "https://gitlab.example.test/x/-/merge_requests/7".into(),
        head_branch: "foundry/x".into(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
        ci_status: "pending".into(),
        review_status: "none".into(),
        staging_status: "none".into(),
        state: PrState::Open,
        review_rounds: 2,
        open_review_issues: Some(0),
        waiting_ci_since: None,
        title: None,
        author: None,
        repo_id: None,
        room_id: None,
        merge_set: None,
        merge_order: None,
        additions: 0,
        deletions: 0,
        diff_preview: None,
    });
    round_trip!(message("m-1", 2, 5.0));

    state.preempt_stack.push(PreemptFrame {
        sprint_id: Some("s-1".into()),
        spec_id: None,
        paused_tasks: vec!["t-001".into()],
        paused_at: 12.0,
        phase: Some(FactoryStatus::ExecutingSprint),
        hotfix_id: Some("hf-1".into()),
        checkpoints: Vec::new(),
    });
    repo.put(state.clone()).await.unwrap();
    assert_eq!(repo.factory_state().await.unwrap(), state);

    repo.kb_put(
        "how?",
        "fp",
        KbResolution::Resolved,
        Some("so".into()),
        vec![],
    )
    .await
    .unwrap();
    assert!(repo.kb_lookup("how?", "fp").await.unwrap().is_some());
    repo.audit(user(), "migrate", "legacy", json!({"count": 1}))
        .await
        .unwrap();
    assert_eq!(repo.list::<AuditRecord>().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn surrealql_injection_payload_stored_literally() {
    let dir = TempDir::new();
    let repo = Repo::new(Arc::new(SurrealKvDb::open(&dir.0).await.unwrap()));
    let payloads = [
        "' OR 1=1 --",
        "1; REMOVE TABLE task;",
        r#"{ "$ne": null }"#,
        "⟩; REMOVE DATABASE main; ⟨",
        "<img src=x onerror=alert(1)>",
        "{{constructor.constructor('alert(1)')()}}",
        "$(cat /etc/passwd) && `whoami`",
        "../../../etc/passwd",
    ];
    for (index, payload) in payloads.iter().enumerate() {
        let mut record = question(payload, payload);
        record.answer = Some((*payload).to_string());
        repo.put(record).await.unwrap();
        let stored: QuestionRecord = repo.get(payload).await.unwrap().unwrap();
        assert_eq!(stored.prompt, *payload);
        assert_eq!(stored.answer.as_deref(), Some(*payload));
        assert_eq!(
            repo.list::<QuestionRecord>().await.unwrap().len(),
            index + 1
        );
        repo.kb_put(payload, "fp", KbResolution::Vague, None, vec![])
            .await
            .unwrap();
        assert!(repo.kb_lookup(payload, "fp").await.unwrap().is_some());
    }
    assert!(repo.list::<TaskRecord>().await.unwrap().is_empty());
}

#[tokio::test]
async fn record_ids_are_bounded() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    for id in ["", "a\nb", &"x".repeat(257)] {
        let result = repo.put(question(id, "p")).await;
        assert!(
            matches!(result, Err(FoundryDbError::InvalidInput(_))),
            "{id:?}"
        );
    }
}

#[tokio::test]
async fn repo_redacts_secret_shaped_strings() {
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
    let repo = Repo::new(Arc::new(FakeFoundryDb::new())).with_redaction(RedactContext::from_pairs(
        [("DEPLOY_TOKEN", "hunter2hunter2")],
    ));

    let mut record = question("q-1", &format!("use {secret}"));
    record.answer = Some("hunter2hunter2".into());
    record.options = vec![secret.into()];
    repo.put(record).await.unwrap();
    let mut note = message("m-1", 1, 1.0);
    note.payload = json!({"deep": [{"key": secret}]});
    repo.send_message(note).await.unwrap();
    repo.kb_put(
        secret,
        "fp",
        KbResolution::Resolved,
        Some(secret.into()),
        vec![],
    )
    .await
    .unwrap();
    repo.audit(agent(), "note", "x", json!({"log": secret}))
        .await
        .unwrap();

    for table in Table::ALL {
        let dump = serde_json::to_string(&repo.db().list(table).await.unwrap()).unwrap();
        assert!(!dump.contains(secret), "{}: {dump}", table.name());
        assert!(!dump.contains("hunter2hunter2"), "{}: {dump}", table.name());
    }
    assert!(repo.kb_lookup(secret, "fp").await.unwrap().is_some());

    let digest = "0123456789abcdef".repeat(4);
    let mut note = message("m-2", 1, 2.0);
    note.payload = json!({"head_sha": digest, "sha_note": secret});
    repo.send_message(note).await.unwrap();
    let stored: AgentMessageRecord = repo.get("m-2").await.unwrap().unwrap();
    assert_eq!(stored.payload["head_sha"], digest.as_str());
    assert_ne!(stored.payload["sha_note"], secret);
}

#[tokio::test]
async fn actor_kind_persisted_explicitly() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(question("q-1", "p")).await.unwrap();
    let mut doc = repo
        .db()
        .get(Table::Question, "q-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc["actor"]["kind"], "agent");

    for forged in [json!({"id": "x"}), json!({"kind": "root", "id": "x"})] {
        doc["actor"] = forged;
        repo.db()
            .upsert(Table::Question, "q-1", doc.clone())
            .await
            .unwrap();
        assert!(repo.get::<QuestionRecord>("q-1").await.is_err());
    }
}

#[tokio::test]
async fn preempt_stack_is_last_in_first_out_under_concurrency() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let frame = |name: &str| PreemptFrame {
        sprint_id: Some(name.into()),
        spec_id: None,
        paused_tasks: vec![],
        paused_at: 1.0,
        phase: None,
        hotfix_id: None,
        checkpoints: Vec::new(),
    };
    repo.push_preempt(frame("first")).await.unwrap();
    let handles: Vec<_> = (0..20)
        .map(|n| {
            let repo = repo.clone();
            let frame = frame(&format!("s-{n}"));
            tokio::spawn(async move { repo.push_preempt(frame).await.unwrap() })
        })
        .collect();
    for handle in handles {
        handle.await.unwrap();
    }
    assert_eq!(repo.factory_state().await.unwrap().preempt_stack.len(), 21);
    for _ in 0..20 {
        repo.pop_preempt().await.unwrap().unwrap();
    }
    let last = repo.pop_preempt().await.unwrap().unwrap();
    assert_eq!(last.sprint_id.as_deref(), Some("first"));
    assert_eq!(repo.pop_preempt().await.unwrap(), None);
}

#[tokio::test]
async fn questions_are_pending_until_answered_once() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(question("q-2", "second")).await.unwrap();
    repo.put(question("q-1", "first")).await.unwrap();
    assert_eq!(repo.pending_questions().await.unwrap().len(), 2);

    let answered = repo.answer_question("q-1", "a", user()).await.unwrap();
    assert_eq!(answered.status, QuestionStatus::Answered);
    assert_eq!(answered.actor, user());
    let pending = repo.pending_questions().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "q-2");
    assert!(repo.answer_question("q-1", "b", user()).await.is_err());
    assert!(repo.answer_question("nope", "b", user()).await.is_err());
}

#[tokio::test]
async fn messages_are_ordered_and_only_the_recipient_acks() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.send_message(message("m-b", 2, 20.0)).await.unwrap();
    repo.send_message(message("m-a", 2, 30.0)).await.unwrap();
    repo.send_message(message("m-c", 3, 10.0)).await.unwrap();
    let generated = repo.send_message(message("", 4, 1.0)).await.unwrap();
    assert!(!generated.is_empty());

    let unread: Vec<_> = repo.unread_messages(2).await.unwrap();
    assert_eq!(
        unread.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["m-b", "m-a"]
    );
    assert!(repo.ack_message("m-b", 3).await.is_err());
    repo.ack_message("m-b", 2).await.unwrap();
    assert_eq!(repo.unread_messages(2).await.unwrap().len(), 1);
}

#[tokio::test]
async fn kb_cache_expires_after_one_hour_and_caps_entries() {
    let (repo, now) = clocked(FakeFoundryDb::new());
    repo.kb_put("q", "fp", KbResolution::Resolved, Some("a".into()), vec![])
        .await
        .unwrap();
    now.fetch_add(KB_CACHE_TTL_SECS - 1, Ordering::SeqCst);
    assert!(repo.kb_lookup("q", "fp").await.unwrap().is_some());
    assert!(repo.kb_lookup("q", "changed").await.unwrap().is_none());
    now.fetch_add(1, Ordering::SeqCst);
    assert!(repo.kb_lookup("q", "fp").await.unwrap().is_none());
    assert_eq!(repo.kb_purge_expired().await.unwrap(), 1);

    for n in 0..KB_CACHE_MAX_ENTRIES + 3 {
        now.fetch_add(1, Ordering::SeqCst);
        repo.kb_put(&format!("q{n}"), "fp", KbResolution::NotFound, None, vec![])
            .await
            .unwrap();
    }
    assert_eq!(
        repo.list::<KbQueryCacheRecord>().await.unwrap().len(),
        KB_CACHE_MAX_ENTRIES
    );
    assert!(repo.kb_lookup("q0", "fp").await.unwrap().is_none());
    let newest = format!("q{}", KB_CACHE_MAX_ENTRIES + 2);
    assert!(repo.kb_lookup(&newest, "fp").await.unwrap().is_some());
}

#[tokio::test]
async fn usage_rolls_up_per_sprint_and_in_total() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(worker_run("a", "s-1", 10, 0.5)).await.unwrap();
    repo.put(worker_run("b", "s-1", 5, 0.25)).await.unwrap();
    repo.put(worker_run("c", "s-2", 1, 1.0)).await.unwrap();
    let sprint = repo.usage(Some("s-1")).await.unwrap();
    assert_eq!((sprint.tokens_used, sprint.cost_usd), (15, 0.75));
    let total = repo.usage(None).await.unwrap();
    assert_eq!((total.tokens_used, total.cost_usd), (16, 1.75));
    assert!(repo.put(worker_run("d", "s-1", 1, f64::NAN)).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_rejects_values_outside_the_contract() {
    let dir = TempDir::new();
    let db = SurrealKvDb::open(&dir.0).await.unwrap();
    let mut unknown_status = serde_json::to_value(question("q", "p")).unwrap();
    unknown_status["status"] = json!("MAYBE");
    let mut wrong_type = task_doc("t");
    wrong_type["retry_count"] = json!("many");
    let mut missing_field = task_doc("t");
    missing_field.as_object_mut().unwrap().remove("code");
    for (table, doc) in [
        (Table::Question, unknown_status),
        (Table::Task, wrong_type),
        (Table::Task, missing_field),
    ] {
        let result = db.upsert(table, "bad", doc).await;
        assert!(
            matches!(result, Err(FoundryDbError::Backend(_))),
            "{result:?}"
        );
        assert_eq!(db.get(table, "bad").await.unwrap(), None);
    }
    db.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_updates_to_one_record_are_not_lost() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(worker_run("a", "s-1", 0, 0.0)).await.unwrap();
    let handles: Vec<_> = (0..50)
        .map(|_| {
            let repo = repo.clone();
            tokio::spawn(async move {
                repo.update::<WorkerRunRecord>("a", |run| run.tokens_used += 1)
                    .await
                    .unwrap();
            })
        })
        .collect();
    for handle in handles {
        handle.await.unwrap();
    }
    let run: WorkerRunRecord = repo.get("a").await.unwrap().unwrap();
    assert_eq!(run.tokens_used, 50);
    let absent = repo
        .update::<WorkerRunRecord>("none", |_| {})
        .await
        .unwrap();
    assert!(absent.is_none());
}
