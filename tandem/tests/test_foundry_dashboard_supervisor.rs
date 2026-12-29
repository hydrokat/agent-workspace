//! Tests for Foundry dashboard supervisor wiring, MCP spawn/despawn lifecycle,
//! atomic failure reporting, automatic symlink repo discovery, and log reset.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};

use tandem::factory::redact::RedactContext;
use tandem::foundry::git::GitManager;
use tandem::foundry::git::worktrees::SystemGit;
use tandem::foundry::orchestrator::supervisor::{Supervisor, SupervisorConfig, report_failure};
use tandem::foundry::runner::RunEnd;
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::session::{RunnerConfig, WorkerRunner};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};
use tandem::foundry::tui::{clear_factory_logs, discover_repos_for_snapshot};
use tandem::mcp::foundry_agents;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

fn init_repo(path: &Path, branch: &str) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "-b", branch]);
    git(path, &["config", "user.name", "test"]);
    git(path, &["config", "user.email", "test@example.com"]);
    fs::write(path.join("README.md"), "ok\n").unwrap();
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-qm", "init"]);
}

fn sample_task(id: &str, sprint: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: None,
        sprint: Some(sprint.into()),
        code: "t-001".into(),
        title: "Spawned work".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec!["src/a.rs".into()],
        depends_on: Vec::new(),
        verify_cmd: None,
        status: TaskStatus::Queued,
        objectives_done: 0,
        objectives_total: 1,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: None,
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: Some("FORGE".into()),
        assignee: None,
    }
}

#[tokio::test]
async fn report_failure_writes_question_task_and_audit_atomically() {
    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db.clone());
    repo.put(sample_task("p-001/t-001", "s-001")).await.unwrap();
    repo.put(AgentSlot {
        id: "agent-01".into(),
        slot_index: 1,
        dwarf_name: "Urist".into(),
        dwarf_role: "coder".into(),
        tech_role: "coder".into(),
        role: SlotRole::for_tech_role("backend"),
        status: SlotStatus::Working,
        current_task: Some("p-001/t-001".into()),
        pid: None,
        heartbeat_at: None,
        room: "FORGE".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "coding".into(),
        mood: "focused".into(),
        last_task: None,
        prs_merged: 0,
        repo_id: None,
        cli: Some("claude".into()),
        model: None,
        tools: Vec::new(),
        bubble: None,
        convo_log: Vec::new(),
        idle_since: None,
        despawned_at: None,
    })
    .await
    .unwrap();

    db.fail_next_apply();
    let err = report_failure(&repo, "p-001/t-001", "boom").await;
    assert!(err.is_err(), "apply failure must be reported");
    assert_eq!(
        repo.get::<TaskRecord>("p-001/t-001")
            .await
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Queued,
        "failed batch must not partially mutate task"
    );
    assert!(repo.list::<QuestionRecord>().await.unwrap().is_empty());
    assert!(repo.list::<AuditRecord>().await.unwrap().is_empty());

    report_failure(&repo, "p-001/t-001", "boom").await.unwrap();
    assert_eq!(
        repo.get::<TaskRecord>("p-001/t-001")
            .await
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::BlockedUser
    );
    assert_eq!(repo.list::<QuestionRecord>().await.unwrap().len(), 1);
    let audits = repo.list::<AuditRecord>().await.unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].action, "supervisor.run_failed");
    assert_eq!(
        repo.get::<AgentSlot>("agent-01")
            .await
            .unwrap()
            .unwrap()
            .status,
        SlotStatus::IdlePub
    );
}

#[tokio::test]
async fn mcp_spawn_starts_real_worker_respects_pause_and_despawn_clears() {
    let root = std::env::temp_dir().join(format!(
        "foundry-dash-sup-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let code = root.join("code");
    let factory_dir = bootstrap::ensure_factory_layout(&root).unwrap();
    init_repo(&code, "trunk");
    let remote = root.join("remote.git");
    git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "trunk",
            remote.to_str().unwrap(),
        ],
    );
    git(
        &code,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&code, &["push", "-q", "origin", "trunk"]);

    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db);
    let mut state = repo.factory_state().await.unwrap();
    state.status = FactoryStatus::ExecutingSprint;
    state.current_sprint = Some("s-001".into());
    state.max_workers = 2;
    state.paused = true;
    repo.put(state).await.unwrap();
    repo.put(sample_task("p-001/t-001", "s-001")).await.unwrap();

    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let agents = MockAgentRunner::new().recording(repo.clone());
    agents.push_ending(Vec::new(), RunEnd::success(None));
    let workers = Arc::new(WorkerRunner::new(
        repo.clone(),
        sync,
        factory_dir.clone(),
        Arc::new(agents.clone()),
        None,
        RunnerConfig::default(),
    ));
    let git_mgr = Arc::new(GitManager::new(code, factory_dir, SystemGit));
    let (done_tx, mut done_rx) = mpsc::channel(4);
    let (nudge_tx, nudge_rx) = mpsc::channel(4);
    let (stop_tx, stop_rx) = watch::channel(false);

    let supervisor = Supervisor::new(
        repo.clone(),
        workers,
        git_mgr,
        SupervisorConfig {
            base_branch: "trunk".into(),
            coders: 1,
            max_workers: 2,
            tick: Duration::from_millis(20),
            auto_assign: true,
        },
        done_tx,
    );
    let handle = tokio::spawn(supervisor.run(nudge_rx, stop_rx));

    let actor = Actor {
        kind: ActorKind::User,
        id: "user".into(),
    };
    foundry_agents::call_tool(
        "foundry_agent_spawn",
        json!({
            "id": "agent-spawn-1",
            "cli": "claude",
            "role": "coder",
            "task_id": "p-001/t-001"
        }),
        &repo,
        actor.clone(),
        &RedactContext::default(),
    )
    .await
    .unwrap();

    let _ = nudge_tx.send(()).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        agents.requests().len(),
        0,
        "paused supervisor must not launch spawned slot"
    );

    let mut st = repo.factory_state().await.unwrap();
    st.paused = false;
    repo.put(st).await.unwrap();
    let _ = nudge_tx.send(()).await;

    let done = tokio::time::timeout(Duration::from_secs(10), done_rx.recv())
        .await
        .expect("spawned worker must complete")
        .expect("done channel open");
    assert_eq!(done.task, "p-001/t-001");
    assert_eq!(agents.requests().len(), 1);

    foundry_agents::call_tool(
        "foundry_agent_despawn",
        json!({ "target": "agent-spawn-1", "reason": "cleanup" }),
        &repo,
        actor,
        &RedactContext::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        repo.get::<AgentSlot>("agent-spawn-1")
            .await
            .unwrap()
            .unwrap()
            .status,
        SlotStatus::TerminatedQuarters
    );

    let _ = stop_tx.send(true);
    let _ = handle.await;
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn discovers_symlink_repos_with_real_branch_and_unknown_ci() {
    let root =
        std::env::temp_dir().join(format!("foundry-repos-{}", uuid::Uuid::new_v4().simple()));
    let ws = root.join("ws");
    let sibling = root.join("api-service");
    init_repo(&ws, "trunk");
    init_repo(&sibling, "develop");
    let links = ws.join("codebase-symlinks");
    fs::create_dir_all(&links).unwrap();
    symlink(&sibling, links.join("api-service")).unwrap();

    let discovered = discover_repos_for_snapshot(&ws, &BTreeMap::new(), &BTreeMap::new());
    let api = discovered
        .get("api-service")
        .expect("linked repo discovered");
    assert_eq!(api.branch, "develop");
    assert_eq!(api.ci_status, "UNKNOWN");
    assert!(api.is_symlink);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clear_factory_logs_removes_plain_files_only() {
    let root = std::env::temp_dir().join(format!("foundry-logs-{}", uuid::Uuid::new_v4().simple()));
    let logs = root.join("logs");
    let outside = root.join("keep.txt");
    fs::create_dir_all(&logs).unwrap();
    fs::write(&outside, "keep").unwrap();
    fs::write(logs.join("run-1.ndjson"), "a").unwrap();
    fs::write(logs.join("run-2.log"), "b").unwrap();
    symlink(&outside, logs.join("link.log")).unwrap();

    let count = clear_factory_logs(&logs).unwrap();
    assert_eq!(count, 2);
    assert!(outside.exists());
    assert!(!logs.join("run-1.ndjson").exists());
    assert!(logs.join("link.log").symlink_metadata().is_ok());

    let _ = fs::remove_dir_all(&root);
}
