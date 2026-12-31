use std::sync::Arc;

use serde_json::{Value, json};
use tandem::factory::redact::RedactContext;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{
    Actor, ActorKind, PrState, PullRequestRecord, QuestionRecord, QuestionStatus, TaskRecord,
    TaskStatus, VcsProvider,
};
use tandem::foundry::store::repo::Repo;
use tandem::mcp::handle_request;
use tandem::mcp::protocol::parse_request_line;
use tandem::mcp::tools::{TOOL_NAMES, tool_definitions};

fn make_repo() -> Repo<FakeFoundryDb> {
    Repo::new(Arc::new(FakeFoundryDb::new()))
}

fn orch() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "orchestrator:s-1".to_string(),
    }
}

fn worker() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "worker:s-1".to_string(),
    }
}

async fn call_tool(
    repo: &Repo<FakeFoundryDb>,
    actor: Actor,
    workspace: Option<&std::path::Path>,
    name: &str,
    arguments: Value,
) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    });
    let parsed = parse_request_line(&req.to_string()).unwrap();
    let resp = handle_request(&parsed, repo, actor, &RedactContext::default(), workspace)
        .await
        .expect("response");
    serde_json::to_value(resp).unwrap()
}

fn payload(resp: &Value) -> Value {
    serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn tool_registry_matches_definitions_exactly() {
    let defs = tool_definitions();
    let arr = defs.as_array().unwrap();
    assert_eq!(arr.len(), TOOL_NAMES.len());
    for def in arr {
        let name = def["name"].as_str().unwrap();
        assert!(
            TOOL_NAMES.contains(&name),
            "missing from TOOL_NAMES: {name}"
        );
        assert_eq!(def["inputSchema"]["additionalProperties"], false, "{name}");
    }
}

#[tokio::test]
async fn foundry_mcp_end_to_end_and_stride_guards() {
    let repo = make_repo();
    let tmp = std::env::temp_dir().join(format!("foundry_mcp_{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let sibling = tmp.join("api-service");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();

    let bad_link = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_repo_add",
        json!({ "path": tmp }),
    )
    .await;
    assert!(bad_link["error"].is_object());

    let non_git = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_repo_add",
        json!({ "path": sibling, "name": "api-service" }),
    )
    .await;
    assert!(non_git["error"].is_object());
    std::fs::create_dir_all(sibling.join(".git")).unwrap();

    let added = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_repo_add",
        json!({ "path": sibling, "name": "api-service", "stack": "Rust/Axum", "branch": "trunk", "color": "#ffb000" }),
    )
    .await;
    assert_eq!(added["result"]["isError"], false, "{added}");
    assert!(ws.join("codebase-symlinks/api-service").is_symlink());
    assert!(
        !format!(
            "{:?}",
            tandem::foundry::tui::dashboard::DashboardEffect::SaveGeminiKey(
                "secret-key-123".into()
            )
        )
        .contains("secret-key-123")
    );
    let sym_logs = ws.join("sym-logs");
    let target_dir = tmp.join("victim-dir");
    std::fs::create_dir_all(&target_dir).unwrap();
    let victim = target_dir.join("keep.txt");
    std::fs::write(&victim, "keep").unwrap();
    std::os::unix::fs::symlink(&target_dir, &sym_logs).unwrap();
    assert_eq!(
        tandem::foundry::tui::clear_factory_logs(&sym_logs).unwrap(),
        0
    );
    assert!(victim.exists());

    let worker_spawn = call_tool(
        &repo,
        worker(),
        Some(&ws),
        "foundry_agent_spawn",
        json!({ "cli": "agy", "role": "coder" }),
    )
    .await;
    assert!(worker_spawn["error"].is_object());

    let bad_cli = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_agent_spawn",
        json!({ "cli": "bash", "role": "coder" }),
    )
    .await;
    assert!(bad_cli["error"].is_object());

    let spawned = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_agent_spawn",
        json!({
            "id": "forge-01",
            "cli": "claude",
            "model": "claude-sonnet-5-6",
            "role": "Backend Architect",
            "tools": ["read", "edit"],
            "repo_id": "api-service",
            "room": "FORGE"
        }),
    )
    .await;
    assert_eq!(spawned["result"]["isError"], false, "{spawned}");

    let dispatched = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_agent_dispatch",
        json!({ "target": "forge-01", "room": "BASTION", "bubble": "audit!" }),
    )
    .await;
    assert_eq!(payload(&dispatched)["dispatched"][0]["room"], "BASTION");

    let idea_dispatch = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_agent_dispatch",
        json!({ "target": "forge-01", "room": "ARCHIVES", "task_id": "idea-3" }),
    )
    .await;
    assert_eq!(idea_dispatch["result"]["isError"], true, "{idea_dispatch}");
    assert_eq!(payload(&idea_dispatch)["error"], "not_a_task");

    let bogus_dispatch = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_agent_dispatch",
        json!({ "target": "forge-01", "room": "FORGE", "task_id": "missing-task" }),
    )
    .await;
    assert_eq!(
        bogus_dispatch["result"]["isError"], true,
        "{bogus_dispatch}"
    );
    assert_eq!(payload(&bogus_dispatch)["error"], "not_a_task");

    let idea = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_idea_create",
        json!({ "title": "Auth v2", "text": "JWT family rotation" }),
    )
    .await;
    let idea_id = payload(&idea)["idea"]["id"].as_str().unwrap().to_string();
    let updated_idea = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_idea_update",
        json!({ "id": idea_id, "sprint": "s-034", "spec": "p-065" }),
    )
    .await;
    assert_eq!(payload(&updated_idea)["idea"]["sprint"], "s-034");

    let commented = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_idea_comment",
        json!({ "id": idea_id, "text": "Looks solid \u{1b}[31mnow\u{1b}[0m" }),
    )
    .await;
    assert_eq!(commented["result"]["isError"], false, "{commented}");
    let comments = payload(&commented)["idea"]["comments"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["author"]["id"], "orchestrator:s-1");
    assert_eq!(comments[0]["text"], "Looks solid now");

    let forged_author = call_tool(
        &repo,
        worker(),
        Some(&ws),
        "foundry_idea_comment",
        json!({ "id": idea_id, "text": "spoof", "author": "user" }),
    )
    .await;
    assert!(
        forged_author["error"].is_object(),
        "forged author param must be rejected: {forged_author}"
    );

    let q = call_tool(
        &repo,
        worker(),
        Some(&ws),
        "foundry_query_create",
        json!({ "prompt": "Enforce v2?", "options": ["Yes", "No"], "repo_id": "api-service", "room_id": "FORGE" }),
    )
    .await;
    let qid = payload(&q)["query"]["id"].as_str().unwrap().to_string();
    let ans = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_query_answer",
        json!({ "id": qid, "answer": "Yes" }),
    )
    .await;
    assert_eq!(payload(&ans)["query"]["status"], "PROCESSING");
    let prog = call_tool(
        &repo,
        worker(),
        Some(&ws),
        "foundry_query_progress",
        json!({ "id": qid, "progress_pct": 100 }),
    )
    .await;
    assert_eq!(payload(&prog)["query"]["status"], "ANSWERED");

    repo.put(PullRequestRecord {
        id: "PR-1".to_string(),
        task: None,
        provider: VcsProvider::Github,
        pr_number: 1,
        url: "https://example/1".to_string(),
        head_branch: "feat/a".to_string(),
        head_sha: "aaa".to_string(),
        ci_status: "PASS".to_string(),
        review_status: "APPROVED".to_string(),
        staging_status: "PENDING".to_string(),
        state: PrState::Open,
        review_rounds: 1,
        open_review_issues: Some(0),
        waiting_ci_since: None,
        title: Some("A".to_string()),
        author: Some("forge-01".to_string()),
        repo_id: Some("api-service".to_string()),
        room_id: Some("FORGE".to_string()),
        merge_set: Some("SET-AUTH".to_string()),
        merge_order: Some(1),
        additions: 10,
        deletions: 2,
        diff_preview: Some("+secret sk-ant-api03-SECRETTOKEN1234567890abcdef\n".to_string()),
    })
    .await
    .unwrap();
    repo.put(PullRequestRecord {
        id: "PR-2".to_string(),
        task: None,
        provider: VcsProvider::Github,
        pr_number: 2,
        url: "https://example/2".to_string(),
        head_branch: "feat/b".to_string(),
        head_sha: "bbb".to_string(),
        ci_status: "RUN".to_string(),
        review_status: "PENDING".to_string(),
        staging_status: "PENDING".to_string(),
        state: PrState::Open,
        review_rounds: 0,
        open_review_issues: None,
        waiting_ci_since: None,
        title: Some("B".to_string()),
        author: Some("forge-01".to_string()),
        repo_id: Some("api-service".to_string()),
        room_id: Some("DEPOT".to_string()),
        merge_set: Some("SET-AUTH".to_string()),
        merge_order: Some(2),
        additions: 5,
        deletions: 1,
        diff_preview: None,
    })
    .await
    .unwrap();

    let diff = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_pr_diff",
        json!({ "id": "PR-1" }),
    )
    .await;
    assert!(!diff.to_string().contains("SECRETTOKEN1234567890abcdef"));

    let bad_set = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_pr_merge_set",
        json!({ "merge_set": "SET-AUTH" }),
    )
    .await;
    assert_eq!(bad_set["result"]["isError"], true);
    assert!(
        bad_set["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("user_confirmation_required")
    );

    let spoof_ci = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_pr_update",
        json!({ "id": "PR-2", "ci_status": "PASS" }),
    )
    .await;
    assert!(
        spoof_ci["error"].is_object(),
        "ci_status must be rejected: {spoof_ci}"
    );

    let agent_approve = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_pr_approve",
        json!({ "id": "PR-2" }),
    )
    .await;
    assert_eq!(agent_approve["result"]["isError"], true);
    assert!(
        agent_approve["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("user_confirmation_required")
    );

    let tui = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_tui_state_update",
        json!({ "active_tab": "PRS", "repo_scope": "api-service", "theme": "ice", "running": false }),
    )
    .await;
    assert_eq!(payload(&tui)["state"]["active_tab"], "PRS");
    assert_eq!(payload(&tui)["state"]["theme"], "ice");
    assert_eq!(payload(&tui)["state"]["running"], false);

    let bad_tab = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_tui_state_update",
        json!({ "active_tab": "INVALID" }),
    )
    .await;
    assert!(bad_tab["error"].is_object());

    let despawn = call_tool(
        &repo,
        orch(),
        Some(&ws),
        "foundry_agent_despawn",
        json!({ "target": "forge-01", "reason": "done" }),
    )
    .await;
    assert_eq!(payload(&despawn)["agent"]["status"], "TERMINATED_QUARTERS");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn agents_cannot_lift_what_holds_a_merge() {
    let repo = make_repo();
    for (id, status) in [
        ("task-1", TaskStatus::MergeReady),
        ("task-2", TaskStatus::BlockedUser),
    ] {
        repo.put(held_task(id, status)).await.unwrap();
    }
    let q = call_tool(
        &repo,
        worker(),
        None,
        "foundry_query_create",
        json!({ "prompt": "Ship it?", "task": "task-1" }),
    )
    .await;
    let qid = payload(&q)["query"]["id"].as_str().unwrap().to_string();

    for (tool, arguments) in [
        ("foundry_query_resolve", json!({ "id": qid })),
        (
            "foundry_query_progress",
            json!({ "id": qid, "progress_pct": 100 }),
        ),
        ("foundry_query_delete", json!({ "id": qid })),
        (
            "foundry_task_update",
            json!({ "id": "task-2", "status": "MERGE_READY" }),
        ),
        (
            "foundry_task_update",
            json!({ "id": "task-2", "status": "MERGED" }),
        ),
    ] {
        let refused = call_tool(&repo, orch(), None, tool, arguments).await;
        assert_eq!(payload(&refused)["error"], "user_only", "{tool}: {refused}");
    }

    let question: QuestionRecord = repo.get(&qid).await.unwrap().unwrap();
    assert_eq!(question.status, QuestionStatus::Pending);
    let task: TaskRecord = repo.get("task-2").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::BlockedUser);
}

fn held_task(id: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: None,
        sprint: None,
        code: id.into(),
        title: "Held".into(),
        file_path: None,
        content_hash: None,
        owned_paths: Vec::new(),
        depends_on: Vec::new(),
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 0,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: None,
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}
