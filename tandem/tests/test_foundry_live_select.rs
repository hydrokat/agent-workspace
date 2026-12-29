use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tandem::foundry::store::bootstrap::ensure_factory_layout;
use tandem::foundry::store::live::{BUS_CAPACITY, EventReceiver, FoundryEvent, LiveBridge};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, FoundryDb, FoundryDbError, SCHEMA, SurrealKvDb};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        // Short, because Unix socket paths have a small length limit.
        let path =
            PathBuf::from("/tmp").join(format!("fl-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn task(id: &str, retries: u32) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: Some("p-001-demo".into()),
        sprint: None,
        code: "t-001".into(),
        title: "T".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status: TaskStatus::Queued,
        objectives_done: 0,
        objectives_total: 1,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: None,
        retry_count: retries,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn question(status: QuestionStatus) -> QuestionRecord {
    QuestionRecord {
        severity: None,
        id: "q-1".into(),
        sprint: None,
        task: None,
        kind: QuestionKind::Decision,
        prompt: "?".into(),
        options: vec![],
        answer: None,
        kb_checked_paths: vec![],
        kb_vagueness_reason: None,
        status,
        actor: Actor {
            kind: ActorKind::Agent,
            id: "slot-1".into(),
        },
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    }
}

fn message(id: &str) -> AgentMessageRecord {
    AgentMessageRecord {
        id: id.into(),
        from_slot: None,
        to_slot: 1,
        sprint: None,
        task: None,
        kind: MessageKind::Handoff,
        payload: json!({}),
        status: MessageStatus::Unread,
        created_at: 1.0,
    }
}

async fn event(events: &mut EventReceiver) -> FoundryEvent {
    tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .expect("no event within 10 s")
        .expect("bridge closed")
}

async fn quiet(events: &mut EventReceiver) {
    let next = tokio::time::timeout(Duration::from_millis(300), events.recv()).await;
    assert!(next.is_err(), "unexpected {next:?}");
}

async fn bridge_contract<D: FoundryDb>(db: Arc<D>) {
    let repo = Repo::new(db.clone());
    let bridge = LiveBridge::start(db).await.unwrap();
    let mut events = bridge.subscribe();

    repo.factory_state().await.unwrap();
    assert!(matches!(
        event(&mut events).await,
        FoundryEvent::StateChanged(_)
    ));
    repo.put(task("a", 0)).await.unwrap();
    assert!(matches!(event(&mut events).await, FoundryEvent::TaskUpdated(t) if t.id == "a"));
    repo.put(question(QuestionStatus::Pending)).await.unwrap();
    assert!(matches!(
        event(&mut events).await,
        FoundryEvent::QuestionPosted(_)
    ));
    repo.put(question(QuestionStatus::Answered)).await.unwrap();
    assert!(matches!(
        event(&mut events).await,
        FoundryEvent::QuestionAnswered(_)
    ));
    repo.send_message(message("m-1")).await.unwrap();
    assert!(matches!(
        event(&mut events).await,
        FoundryEvent::AgentMessageReceived(_)
    ));
    repo.ack_message("m-1", 1).await.unwrap();
    quiet(&mut events).await;
    repo.kb_put("q", "fp", KbResolution::Resolved, None, vec![])
        .await
        .unwrap();
    quiet(&mut events).await;
    repo.delete::<TaskRecord>("a").await.unwrap();
    assert!(matches!(event(&mut events).await, FoundryEvent::Removed { id, .. } if id == "a"));

    bridge.shutdown().await;
    assert!(events.recv().await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_bridge_emits_typed_events() {
    bridge_contract(Arc::new(FakeFoundryDb::new())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn surreal_live_select_emits_typed_events() {
    let dir = TempDir::new();
    bridge_contract(Arc::new(SurrealKvDb::open(&dir.0).await.unwrap())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rapid_updates_to_one_record_are_coalesced() {
    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db.clone());
    let bridge = LiveBridge::start(db).await.unwrap();
    let mut events = bridge.subscribe();
    for retries in 0..200 {
        repo.put(task("a", retries)).await.unwrap();
    }
    let mut received = 0;
    loop {
        received += 1;
        if let FoundryEvent::TaskUpdated(t) = event(&mut events).await
            && t.retry_count == 199
        {
            break;
        }
    }
    assert!(received < 20, "{received} events for 200 writes");
}

#[tokio::test(flavor = "multi_thread")]
async fn lagged_live_subscriber_triggers_resync() {
    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db.clone());
    let bridge = LiveBridge::start(db).await.unwrap();
    let mut slow = bridge.subscribe();
    let mut watcher = bridge.subscribe();
    let writes = BUS_CAPACITY + 200;
    for n in 0..writes {
        repo.put(task(&format!("t{n}"), 0)).await.unwrap();
    }
    let last = format!("t{}", writes - 1);
    loop {
        match event(&mut watcher).await {
            FoundryEvent::TaskUpdated(t) if t.id == last => break,
            _ => {}
        }
    }
    assert_eq!(event(&mut slow).await, FoundryEvent::ResyncRequired);
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn factory_bootstrap_sets_private_modes_and_gitignore() {
    let dir = TempDir::new();
    let root = ensure_factory_layout(&dir.0).unwrap();
    assert_eq!(root, dir.0.join(".factory"));
    for sub in ["", "state.db", "logs", "worktrees", "idle-activities"] {
        assert_eq!(mode(&root.join(sub)), 0o700, "{sub:?}");
    }
    for file in [".gitignore", "schema.surql"] {
        assert_eq!(mode(&root.join(file)), 0o600, "{file}");
    }
    assert_eq!(fs::read_to_string(root.join(".gitignore")).unwrap(), "*\n");
    assert_eq!(
        fs::read_to_string(root.join("schema.surql")).unwrap(),
        SCHEMA
    );
    ensure_factory_layout(&dir.0).unwrap();
}

#[test]
fn bootstrap_keeps_an_existing_gitignore_and_still_ignores_foundry_files() {
    let dir = TempDir::new();
    fs::create_dir_all(dir.0.join(".factory")).unwrap();
    fs::write(dir.0.join(".factory/.gitignore"), "mine.txt\n").unwrap();
    ensure_factory_layout(&dir.0).unwrap();
    ensure_factory_layout(&dir.0).unwrap();
    let text = fs::read_to_string(dir.0.join(".factory/.gitignore")).unwrap();
    assert!(text.starts_with("mine.txt\n"), "{text}");
    assert_eq!(text.matches("state.db*\n").count(), 1, "{text}");
    for entry in ["foundry.sock", "logs/", "worktrees/", "schema.surql"] {
        assert!(text.lines().any(|l| l == entry), "{entry}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn factory_dir_symlink_rejected() {
    for name in [
        ".factory",
        ".factory/logs",
        ".factory/state.db",
        ".factory/foundry.sock",
        ".factory/.gitignore",
        ".factory/schema.surql",
    ] {
        let dir = TempDir::new();
        let outside = TempDir::new();
        let link = dir.0.join(name);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.0.join("x"), &link).unwrap();
        let result = ensure_factory_layout(&dir.0);
        assert!(
            matches!(result, Err(FoundryDbError::Symlink(_))),
            "{name}: {result:?}"
        );
        assert!(fs::read_dir(&outside.0).unwrap().next().is_none(), "{name}");
    }
}

#[cfg(unix)]
mod ipc {
    use super::*;
    use serde_json::Value;
    use tandem::foundry::store::ipc::{IpcServer, MAX_REQUEST_BYTES, socket_path};
    use tandem::foundry::store::sync::MarkdownSync;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    const T1: &str = "specs/p-001-demo/t-001.md";

    struct Setup {
        dir: TempDir,
        repo: Repo<FakeFoundryDb>,
        server: IpcServer,
        token: String,
    }

    async fn setup() -> Setup {
        let dir = TempDir::new();
        fs::create_dir_all(dir.0.join("specs/p-001-demo")).unwrap();
        fs::write(dir.0.join("specs/p-001-demo/impl.md"), "# P\n").unwrap();
        fs::write(
            dir.0.join(T1),
            "# t-001: T\n\n## Objectives\n- [ ] a\n\n## Status\n- [ ] Pending\n",
        )
        .unwrap();
        ensure_factory_layout(&dir.0).unwrap();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        let sync = Arc::new(MarkdownSync::new(repo.clone(), &dir.0));
        sync.sync_all().await.unwrap();
        repo.put(AgentSlot {
            role: None,
            id: "slot-1".into(),
            slot_index: 1,
            dwarf_name: "Urist".into(),
            dwarf_role: "Mason".into(),
            tech_role: "backend".into(),
            status: SlotStatus::Working,
            current_task: Some("p-001-demo/t-001".into()),
            pid: None,
            heartbeat_at: None,
            room: "forge".into(),
            pos_x: 0,
            pos_y: 0,
            activity: "coding".into(),
            mood: "ok".into(),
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
        })
        .await
        .unwrap();
        let server = IpcServer::start(&dir.0, repo.clone(), sync).await.unwrap();
        let token = server.register_slot(1);
        Setup {
            dir,
            repo,
            server,
            token,
        }
    }

    async fn send(setup: &Setup, line: &str) -> Value {
        let stream = UnixStream::connect(setup.server.path()).await.unwrap();
        let (read, mut write) = stream.into_split();
        let _ = write.write_all(format!("{line}\n").as_bytes()).await;
        let mut reply = String::new();
        BufReader::new(read).read_line(&mut reply).await.unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    async fn call(setup: &Setup, request: Value) -> Value {
        send(
            setup,
            &json!({"token": setup.token, "request": request}).to_string(),
        )
        .await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn socket_is_private_and_serves_typed_operations() {
        let setup = setup().await;
        assert_eq!(
            setup.server.path(),
            setup.dir.0.join(".factory/foundry.sock")
        );
        assert_eq!(mode(setup.server.path()), 0o600);

        let state = call(&setup, json!({"op": "query_state"})).await;
        assert_eq!(state["ok"], true, "{state}");
        assert_eq!(state["result"]["tasks"][0]["id"], "p-001-demo/t-001");

        let ticked = call(
            &setup,
            json!({"op": "tick_checkbox", "spec": "p-001-demo", "task": "t-001",
                   "section": "objectives", "index": 0}),
        )
        .await;
        assert_eq!(ticked["ok"], true, "{ticked}");
        let done = call(
            &setup,
            json!({"op": "set_status", "spec": "p-001-demo", "task": "t-001", "status": "DONE"}),
        )
        .await;
        assert_eq!(done["ok"], true, "{done}");
        let file = fs::read_to_string(setup.dir.0.join(T1)).unwrap();
        // An agent cannot finish a task on its own: it stays coding until the
        // host opens the pull request.
        assert!(
            file.contains("- [x] a") && file.contains("- [ ] In Progress"),
            "{file}"
        );

        let sent = call(
            &setup,
            json!({"op": "send_message", "to_slot": 1, "kind": "STATUS_NOTE",
                   "payload": {"note": "hi"}}),
        )
        .await;
        assert_eq!(sent["ok"], true, "{sent}");
        let listed = call(&setup, json!({"op": "list_messages"})).await;
        let id = listed["result"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(listed["result"][0]["from_slot"], 1);
        assert_eq!(
            call(&setup, json!({"op": "ack_message", "id": id})).await["ok"],
            true
        );

        setup
            .repo
            .kb_put(
                "q",
                &MarkdownSync::new(setup.repo.clone(), &setup.dir.0)
                    .context_fingerprint()
                    .unwrap(),
                KbResolution::Resolved,
                Some("yes".into()),
                vec![],
            )
            .await
            .unwrap();
        let hit = call(&setup, json!({"op": "kb_lookup", "query": "q"})).await;
        assert_eq!(hit["result"]["answer"], "yes", "{hit}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ipc_rejects_raw_surrealql_and_user_actor_spoof() {
        let setup = setup().await;
        for request in [
            json!({"op": "query", "sql": "REMOVE TABLE task"}),
            json!({"op": "query_state", "sql": "REMOVE TABLE task"}),
            json!({"op": "list_messages", "slot": 2}),
            json!({"op": "send_message", "to_slot": 2, "kind": "SUMMON", "payload": {},
                   "actor": {"kind": "user", "id": "me"}}),
            json!({"op": "send_message", "to_slot": 2, "kind": "SUMMON", "payload": {},
                   "from_slot": 3}),
            json!({"op": "set_status", "spec": "p-001-demo", "task": "t-001",
                   "status": "MERGED"}),
        ] {
            let reply = call(&setup, request.clone()).await;
            assert_eq!(reply["ok"], false, "{request}: {reply}");
        }
        let extra = json!({"token": setup.token, "request": {"op": "query_state"},
                           "actor": {"kind": "user", "id": "me"}});
        assert_eq!(send(&setup, &extra.to_string()).await["ok"], false);
        assert!(
            setup
                .repo
                .list::<AgentMessageRecord>()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ipc_binds_each_request_to_its_slot() {
        let setup = setup().await;
        let forged = json!({"token": "nope", "request": {"op": "query_state"}});
        assert_eq!(send(&setup, &forged.to_string()).await["ok"], false);

        let other = setup.server.register_slot(2);
        let tick = json!({"token": other, "request":
            {"op": "tick_checkbox", "spec": "p-001-demo", "task": "t-001",
             "section": "objectives", "index": 0}});
        let reply = send(&setup, &tick.to_string()).await;
        assert_eq!(reply["ok"], false, "{reply}");

        setup.repo.send_message(message("m-1")).await.unwrap();
        let steal = json!({"token": other, "request": {"op": "ack_message", "id": "m-1"}});
        assert_eq!(send(&setup, &steal.to_string()).await["ok"], false);

        let before = fs::read_to_string(setup.dir.0.join(T1)).unwrap();
        let beyond = call(
            &setup,
            json!({"op": "tick_checkbox", "spec": "p-001-demo", "task": "t-001",
                   "section": "objectives", "index": 7}),
        )
        .await;
        assert_eq!(beyond["ok"], false, "{beyond}");
        assert_eq!(fs::read_to_string(setup.dir.0.join(T1)).unwrap(), before);

        let reissued = setup.server.register_slot(1);
        let query = |token: &str| json!({"token": token, "request": {"op": "query_state"}});
        assert_eq!(
            send(&setup, &query(&setup.token).to_string()).await["ok"],
            false
        );
        assert_eq!(
            send(&setup, &query(&reissued).to_string()).await["ok"],
            true
        );

        setup.server.revoke_slot(1);
        assert_eq!(
            send(&setup, &query(&reissued).to_string()).await["ok"],
            false
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ipc_oversized_request_rejected() {
        let setup = setup().await;
        let huge = "x".repeat(MAX_REQUEST_BYTES + 10);
        let reply = send(&setup, &huge).await;
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains("too large"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_removes_the_socket_and_a_stale_one_is_replaced() {
        let setup = setup().await;
        let path = setup.server.path().to_path_buf();
        setup.server.shutdown().await;
        assert!(!path.exists());

        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let sync = Arc::new(MarkdownSync::new(setup.repo.clone(), &setup.dir.0));
        let server = IpcServer::start(&setup.dir.0, setup.repo.clone(), sync.clone())
            .await
            .unwrap();
        server.shutdown().await;

        fs::write(&path, "not a socket").unwrap();
        assert!(
            IpcServer::start(&setup.dir.0, setup.repo.clone(), sync)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "not a socket");
    }

    #[test]
    fn a_workspace_too_deep_for_a_socket_gets_a_short_private_path() {
        let deep = PathBuf::from("/tmp").join("d".repeat(120));
        let path = socket_path(&deep);
        assert!(path.as_os_str().len() < 100, "{path:?}");
        assert_eq!(path, socket_path(&deep));
        assert_ne!(path, socket_path(&deep.join("other")));
    }
}
