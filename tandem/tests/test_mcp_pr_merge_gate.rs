//! Security & correctness tests for MCP live forge merge gating.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use tandem::factory::redact::RedactContext;
use tandem::foundry::forge::{Check, ForgeError, MergeState, Mergeable, ReviewDecision};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::mcp::foundry_prs::{LiveMergeGate, call_tool_with_gate};
use tandem::prs::CiStatus;

#[derive(Default)]
struct FakeGate {
    states: Mutex<BTreeMap<u64, MergeState>>,
    checks: Mutex<BTreeMap<String, Vec<Check>>>,
    fail_merge: Mutex<BTreeMap<u64, String>>,
    merged: Mutex<Vec<(u64, String, bool)>>,
}

impl FakeGate {
    fn set_pr(&self, num: u64, sha: &str, review: ReviewDecision, ci_ok: bool) {
        self.states.lock().unwrap().insert(
            num,
            MergeState {
                open: true,
                draft: false,
                mergeable: Mergeable::Yes,
                blocked: false,
                review,
                head_sha: sha.into(),
            },
        );
        self.checks.lock().unwrap().insert(
            sha.into(),
            vec![Check {
                id: format!("chk-{num}"),
                run_id: format!("run-{num}"),
                name: "ci".into(),
                workflow: "ci".into(),
                status: if ci_ok {
                    CiStatus::Passed
                } else {
                    CiStatus::Failed
                },
                conclusion: Some(if ci_ok { "success" } else { "failure" }.into()),
                failure: None,
                started_at: None,
                completed_at: None,
                url: format!("https://example.test/pr/{num}/checks"),
            }],
        );
    }
}

impl LiveMergeGate for FakeGate {
    fn merge_state(&self, pr_number: u64) -> Result<MergeState, ForgeError> {
        self.states
            .lock()
            .unwrap()
            .get(&pr_number)
            .cloned()
            .ok_or(ForgeError::Cli("missing_pr"))
    }

    fn list_checks(&self, head_sha: &str) -> Result<Vec<Check>, ForgeError> {
        Ok(self
            .checks
            .lock()
            .unwrap()
            .get(head_sha)
            .cloned()
            .unwrap_or_default())
    }

    fn merge_pr(&self, pr_number: u64, head_sha: &str, force: bool) -> Result<(), ForgeError> {
        if self.fail_merge.lock().unwrap().contains_key(&pr_number) {
            return Err(ForgeError::Cli("forge_refused"));
        }
        self.merged
            .lock()
            .unwrap()
            .push((pr_number, head_sha.into(), force));
        Ok(())
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "user".into(),
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "orchestrator".into(),
    }
}

fn sample_pr(
    id: &str,
    num: u64,
    sha: &str,
    set: Option<&str>,
    order: Option<u32>,
) -> PullRequestRecord {
    PullRequestRecord {
        id: id.into(),
        task: None,
        provider: VcsProvider::Github,
        pr_number: num,
        url: format!("https://example.test/pr/{num}"),
        head_branch: format!("foundry/{id}"),
        head_sha: sha.into(),
        ci_status: "PASS".into(),
        review_status: "APPROVED".into(),
        staging_status: "PENDING".into(),
        state: PrState::Open,
        review_rounds: 1,
        open_review_issues: Some(0),
        waiting_ci_since: None,
        title: Some(id.into()),
        author: Some("foundry".into()),
        repo_id: None,
        room_id: None,
        merge_set: set.map(str::to_string),
        merge_order: order,
        additions: 1,
        deletions: 0,
        diff_preview: None,
    }
}

fn body(res: &Value) -> Value {
    let text = res["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn spoofed_ci_and_review_and_agent_merge_are_refused() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(sample_pr("PR-1", 1, "sha1", None, None))
        .await
        .unwrap();
    let gate = Arc::new(FakeGate::default());
    gate.set_pr(1, "sha1", ReviewDecision::ChangesRequested, false);
    let red = RedactContext::default();

    assert!(
        call_tool_with_gate(
            "foundry_pr_update",
            json!({ "id": "PR-1", "ci_status": "PASS" }),
            &repo,
            user(),
            &red,
            Some(gate.clone()),
        )
        .await
        .is_err()
    );
    assert!(
        call_tool_with_gate(
            "foundry_pr_update",
            json!({ "id": "PR-1", "review_status": "APPROVED" }),
            &repo,
            user(),
            &red,
            Some(gate.clone()),
        )
        .await
        .is_err()
    );

    let agent_force = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-1", "expected_head_sha": "sha1", "force": true, "ack": "bypass" }),
        &repo,
        agent(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(agent_force["isError"], true);
    assert_eq!(body(&agent_force)["error"], "user_confirmation_required");

    let live_blocked = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-1", "expected_head_sha": "sha1" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(live_blocked["isError"], true);
    assert_eq!(body(&live_blocked)["error"], "not_ready");
    assert!(gate.merged.lock().unwrap().is_empty());
    assert_eq!(
        repo.get::<PullRequestRecord>("PR-1")
            .await
            .unwrap()
            .unwrap()
            .state,
        PrState::Open
    );

    let no_ack = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-1", "expected_head_sha": "sha1", "force": true, "ack": "  " }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(body(&no_ack)["error"], "ack_required");

    let user_force = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-1", "expected_head_sha": "sha1", "force": true, "ack": "hotfix approved by user" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(user_force["isError"], false, "{user_force}");
    assert_eq!(
        gate.merged.lock().unwrap().as_slice(),
        &[(1, "sha1".into(), true)]
    );
    assert_eq!(
        repo.get::<PullRequestRecord>("PR-1")
            .await
            .unwrap()
            .unwrap()
            .state,
        PrState::Merged
    );
}

#[tokio::test]
async fn merge_set_checks_live_and_stops_at_first_failure() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(sample_pr("PR-1", 1, "sha1", Some("SET-1"), Some(1)))
        .await
        .unwrap();
    repo.put(sample_pr("PR-2", 2, "sha2", Some("SET-1"), Some(2)))
        .await
        .unwrap();
    let gate = Arc::new(FakeGate::default());
    gate.set_pr(1, "sha1", ReviewDecision::Approved, true);
    gate.set_pr(2, "sha2", ReviewDecision::Approved, true);
    gate.fail_merge.lock().unwrap().insert(2, "conflict".into());
    let red = RedactContext::default();

    let res = call_tool_with_gate(
        "foundry_pr_merge_set",
        json!({ "merge_set": "SET-1" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(res["isError"], true);
    let payload = body(&res);
    assert_eq!(payload["error"], "merge_failed");
    assert_eq!(payload["merged"], json!(["PR-1"]));
    assert_eq!(payload["failed"], "PR-2");
    assert_eq!(
        repo.get::<PullRequestRecord>("PR-1")
            .await
            .unwrap()
            .unwrap()
            .state,
        PrState::Merged
    );
    assert_eq!(
        repo.get::<PullRequestRecord>("PR-2")
            .await
            .unwrap()
            .unwrap()
            .state,
        PrState::Open
    );
}

#[tokio::test]
async fn missing_forge_gate_fails_closed() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(sample_pr("PR-9", 9, "sha9", None, None))
        .await
        .unwrap();
    let res = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-9", "expected_head_sha": "sha9" }),
        &repo,
        user(),
        &RedactContext::default(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(body(&res)["error"], "forge_unavailable");
    assert_eq!(
        repo.get::<PullRequestRecord>("PR-9")
            .await
            .unwrap()
            .unwrap()
            .state,
        PrState::Open
    );
}

#[tokio::test]
async fn security_guards_block_audit_tamper_draft_force_and_review_override() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(sample_pr("PR-D", 10, "sha10", None, None))
        .await
        .unwrap();
    repo.put(ReviewCycleRecord {
        id: "rc-1".into(),
        task: "t-1".into(),
        pull_request: "PR-D".into(),
        head_sha: "sha10".into(),
        round: 1,
        verdict: ReviewVerdict::Pass,
        blocking_issues: 0,
        summary: None,
        reviewer_slot: Some(1),
        at: 10.0,
    })
    .await
    .unwrap();
    let gate = Arc::new(FakeGate::default());
    gate.set_pr(10, "sha10", ReviewDecision::ChangesRequested, true);
    let red = RedactContext::default();

    let override_attempt = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-D", "expected_head_sha": "sha10" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(body(&override_attempt)["error"], "not_ready");
    assert_eq!(
        body(&override_attempt)["review_status"],
        "CHANGES_REQUESTED"
    );

    gate.states.lock().unwrap().get_mut(&10).unwrap().draft = true;
    let draft_force = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-D", "expected_head_sha": "sha10", "force": true, "ack": "force" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(body(&draft_force)["error"], "not_mergeable");
    assert!(gate.merged.lock().unwrap().is_empty());

    assert_eq!(
        tandem::mcp::tool_policy("foundry_activity_delete"),
        tandem::mcp::ToolPolicy::OrchestratorOrUser
    );
    assert_eq!(
        tandem::mcp::tool_policy("foundry_query_answer"),
        tandem::mcp::ToolPolicy::OrchestratorOrUser
    );
    let del_confirm = tandem::mcp::foundry_work::call_tool(
        "foundry_activity_delete",
        json!({ "id": "confirm:auto-merge:on" }),
        &repo,
        user(),
        &red,
        None,
    )
    .await
    .unwrap();
    assert_eq!(body(&del_confirm)["error"], "protected_record");

    let stale_sha = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-D", "expected_head_sha": "deadbeef" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(body(&stale_sha)["error"], "stale_head_sha");

    let mut merged_pr = sample_pr("PR-M", 11, "sha11", None, None);
    merged_pr.state = PrState::Merged;
    repo.put(merged_pr).await.unwrap();
    let already_merged = call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "PR-M", "expected_head_sha": "sha11", "force": true, "ack": "force" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(body(&already_merged)["error"], "not_open");

    let empty_set = call_tool_with_gate(
        "foundry_pr_merge_set",
        json!({ "merge_set": "NO-SUCH-SET" }),
        &repo,
        user(),
        &red,
        Some(gate.clone()),
    )
    .await
    .unwrap();
    assert_eq!(empty_set["isError"], true);
}

#[test]
fn orchestrator_only_policy_covers_all_privileged_tools() {
    for name in [
        "foundry_agent_spawn",
        "foundry_agent_despawn",
        "foundry_agent_dispatch",
        "foundry_idea_delete",
        "foundry_repo_add",
        "foundry_repo_update",
        "foundry_repo_delete",
        "foundry_pr_approve",
        "foundry_pr_update",
        "foundry_pr_merge",
        "foundry_pr_merge_set",
        "foundry_pr_delete",
        "foundry_query_answer",
        "foundry_query_delete",
        "foundry_tui_state_update",
        "foundry_activity_update",
        "foundry_activity_delete",
        "foundry_activity_clear",
        "sprint_delete",
        "tandem_mode_switch",
        "kb_sync",
    ] {
        assert_eq!(
            tandem::mcp::tool_policy(name),
            tandem::mcp::ToolPolicy::OrchestratorOrUser,
            "{name} must be OrchestratorOrUser"
        );
    }
}
