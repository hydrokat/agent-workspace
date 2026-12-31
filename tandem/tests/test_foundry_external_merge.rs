//! A merge is recorded on the request and on its task, wherever it was made.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use common::TempDir;
use serde_json::{Value, json};
use tandem::factory::redact::RedactContext;
use tandem::foundry::forge::{Check, ForgeError, MergeState, Mergeable, ReviewDecision};
use tandem::foundry::orchestrator::vcs_poller::VcsPoller;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::mcp::foundry_prs::{LiveMergeGate, call_tool_with_gate};
use tandem::prs::{CiStatus, CliRun, CliRunner, Runners};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const FIRST: &str = "foundry/sprint-s-001-p-001-t-001";
const SECOND: &str = "foundry/sprint-s-001-p-001-t-002";
const TASK: &str = "t-001";

type Db = Repo<FakeFoundryDb>;

/// What the forge lists, open and closed.
#[derive(Clone, Default)]
struct Forge {
    open: Arc<Mutex<Vec<Value>>>,
    closed: Arc<Mutex<Vec<Value>>>,
}

impl Forge {
    fn open_with(&self, pulls: Vec<Value>) {
        *self.open.lock().unwrap() = pulls;
    }

    fn closed_with(&self, pulls: Vec<Value>) {
        *self.closed.lock().unwrap() = pulls;
    }

    fn runners(&self) -> Runners {
        let forge = self.clone();
        let gh: CliRunner = Arc::new(move |_: &Path, args: &[String]| {
            let has = |s: &str| args.iter().any(|a| a == s);
            let body = match (args[0].as_str(), args[1].as_str()) {
                ("pr", "list") if has("open") => forge.open.lock().unwrap().clone(),
                ("pr", "list") if has("closed") => forge.closed.lock().unwrap().clone(),
                _ => vec![],
            };
            Ok(CliRun {
                code: 0,
                stdout: Value::Array(body).to_string(),
                stderr: String::new(),
            })
        });
        Runners {
            glab: gh.clone(),
            gh,
        }
    }
}

fn listed(number: u64, branch: &str, state: &str) -> Value {
    json!({
        "number": number,
        "title": format!("PR {number}"),
        "author": {"login": "dev"},
        "state": state,
        "isDraft": false,
        "url": format!("https://github.com/o/ws/pull/{number}"),
        "createdAt": "2026-12-01T00:00:00Z",
        "closedAt": null,
        "mergedAt": if state == "MERGED" { json!("2026-12-02T00:00:00Z") } else { Value::Null },
        "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "SUCCESS"}],
        "headRefName": branch,
        "headRefOid": HEAD
    })
}

fn workspace() -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "git@github.com:o/ws.git"],
    ] {
        let git = Command::new("git").arg("-C").arg(&ws).args(args).status();
        assert!(git.unwrap().success());
    }
    (tmp, ws)
}

fn task(id: &str, branch: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: Some("p-001-demo".into()),
        sprint: Some("s-001".into()),
        code: id.into(),
        title: "Rate limit guard".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 0,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: Some(branch.into()),
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn pull(id: &str, task: &str, number: u64, state: PrState) -> PullRequestRecord {
    PullRequestRecord {
        id: id.into(),
        task: Some(task.into()),
        provider: VcsProvider::Github,
        pr_number: number,
        url: format!("https://github.com/o/ws/pull/{number}"),
        head_branch: FIRST.into(),
        head_sha: HEAD.into(),
        ci_status: "PASSED".into(),
        review_status: "PASS".into(),
        staging_status: "PENDING".into(),
        state,
        review_rounds: 1,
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
    }
}

async fn db() -> Db {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(task(TASK, FIRST, TaskStatus::MergeReady))
        .await
        .unwrap();
    repo.put(task("t-002", SECOND, TaskStatus::MergeReady))
        .await
        .unwrap();
    repo
}

async fn poll(repo: &Db, ws: &Path, forge: &Forge) {
    VcsPoller::new(repo.clone(), ws.to_path_buf(), forge.runners())
        .poll_once()
        .await
        .unwrap();
}

async fn status(repo: &Db, id: &str) -> TaskStatus {
    repo.get::<TaskRecord>(id).await.unwrap().unwrap().status
}

async fn set_status(repo: &Db, id: &str, status: TaskStatus) {
    repo.update::<TaskRecord>(id, |t| t.status = status)
        .await
        .unwrap();
}

async fn audits(repo: &Db, action: &str) -> Vec<AuditRecord> {
    let all: Vec<AuditRecord> = repo.list().await.unwrap();
    all.into_iter().filter(|a| a.action == action).collect()
}

async fn cards(repo: &Db) -> Vec<String> {
    let all: Vec<AgentMessageRecord> = repo.list().await.unwrap();
    all.into_iter()
        .filter_map(|m| m.payload["text"].as_str().map(String::from))
        .collect()
}

#[tokio::test]
async fn a_request_merged_on_the_forge_finishes_its_task() {
    let (_tmp, ws) = workspace();
    let repo = db().await;
    let forge = Forge::default();
    forge.open_with(vec![listed(7, FIRST, "OPEN")]);
    poll(&repo, &ws, &forge).await;
    assert_eq!(status(&repo, TASK).await, TaskStatus::MergeReady);

    forge.open_with(vec![]);
    forge.closed_with(vec![listed(7, FIRST, "MERGED")]);
    poll(&repo, &ws, &forge).await;

    assert_eq!(status(&repo, TASK).await, TaskStatus::Merged);
    assert_eq!(status(&repo, "t-002").await, TaskStatus::MergeReady);
    let outside = audits(&repo, "merge.outside_foundry").await;
    assert_eq!(outside.len(), 1);
    assert_eq!(outside[0].subject, "github:7");
    assert_eq!(outside[0].details["head_sha"], HEAD);
}

#[tokio::test]
async fn a_task_left_behind_by_a_merged_request_is_repaired_once() {
    let (_tmp, ws) = workspace();
    let repo = db().await;
    repo.put(pull("pr-old", TASK, 7, PrState::Merged))
        .await
        .unwrap();
    let forge = Forge::default();

    poll(&repo, &ws, &forge).await;
    assert_eq!(status(&repo, TASK).await, TaskStatus::Merged);

    set_status(&repo, TASK, TaskStatus::Queued).await;
    poll(&repo, &ws, &forge).await;

    assert_eq!(status(&repo, TASK).await, TaskStatus::Queued);
    assert_eq!(audits(&repo, "merge.outside_foundry").await.len(), 1);
}

#[tokio::test]
async fn a_task_that_was_already_merged_is_not_called_merged_outside() {
    let (_tmp, ws) = workspace();
    let repo = db().await;
    set_status(&repo, TASK, TaskStatus::Merged).await;
    repo.put(pull("pr-old", TASK, 7, PrState::Merged))
        .await
        .unwrap();
    let forge = Forge::default();

    poll(&repo, &ws, &forge).await;
    set_status(&repo, TASK, TaskStatus::Queued).await;
    poll(&repo, &ws, &forge).await;

    assert_eq!(status(&repo, TASK).await, TaskStatus::Queued);
    assert!(audits(&repo, "merge.outside_foundry").await.is_empty());
}

#[tokio::test]
async fn a_request_closed_without_merging_leaves_its_task() {
    let (_tmp, ws) = workspace();
    let repo = db().await;
    let forge = Forge::default();
    forge.open_with(vec![listed(7, FIRST, "OPEN")]);
    poll(&repo, &ws, &forge).await;

    forge.open_with(vec![]);
    forge.closed_with(vec![listed(7, FIRST, "CLOSED")]);
    poll(&repo, &ws, &forge).await;

    assert_eq!(status(&repo, TASK).await, TaskStatus::MergeReady);
    assert!(audits(&repo, "merge.outside_foundry").await.is_empty());
}

#[tokio::test]
async fn a_task_with_another_open_request_is_left_alone() {
    let (_tmp, ws) = workspace();
    let repo = db().await;
    repo.put(pull("pr-first", TASK, 7, PrState::Merged))
        .await
        .unwrap();
    repo.put(pull("pr-second", TASK, 8, PrState::Open))
        .await
        .unwrap();

    poll(&repo, &ws, &Forge::default()).await;

    assert_eq!(status(&repo, TASK).await, TaskStatus::MergeReady);
}

#[tokio::test]
async fn an_automatic_merge_found_after_a_restart_is_announced_not_called_outside() {
    let (_tmp, ws) = workspace();
    let repo = db().await;
    repo.put(pull("pr-auto", TASK, 7, PrState::Merged))
        .await
        .unwrap();
    repo.put(AuditRecord {
        id: format!("auto-merge:pr-auto:{HEAD}"),
        at: repo.now(),
        actor: Actor {
            kind: ActorKind::System,
            id: "auto-merge".into(),
        },
        action: "merge.auto_executed".into(),
        subject: "github:7".into(),
        details: json!({ "head_sha": HEAD }),
    })
    .await
    .unwrap();

    poll(&repo, &ws, &Forge::default()).await;

    assert_eq!(status(&repo, TASK).await, TaskStatus::Merged);
    assert!(audits(&repo, "merge.outside_foundry").await.is_empty());
    let said = cards(&repo).await;
    assert!(
        said.iter().any(|t| t.starts_with("Merged automatically:")),
        "{said:?}"
    );
}

struct Gate;

impl LiveMergeGate for Gate {
    fn merge_state(&self, _pr: u64) -> Result<MergeState, ForgeError> {
        Ok(MergeState {
            head_sha: HEAD.into(),
            open: true,
            draft: false,
            mergeable: Mergeable::Yes,
            review: ReviewDecision::Approved,
            blocked: false,
        })
    }

    fn list_checks(&self, _head: &str) -> Result<Vec<Check>, ForgeError> {
        Ok(vec![Check {
            id: "job".into(),
            run_id: "run".into(),
            name: "build".into(),
            workflow: "ci".into(),
            status: CiStatus::Passed,
            conclusion: None,
            failure: None,
            started_at: None,
            completed_at: None,
            url: String::new(),
        }])
    }

    fn merge_pr(&self, _pr: u64, _head: &str, _force: bool) -> Result<(), ForgeError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_merge_through_the_tools_records_the_task_and_passed_ci() {
    let repo = db().await;
    let mut open = pull("pr-tool", TASK, 7, PrState::Open);
    open.ci_status = "PENDING".into();
    repo.put(open).await.unwrap();
    let user = Actor {
        kind: ActorKind::User,
        id: "me".into(),
    };

    call_tool_with_gate(
        "foundry_pr_merge",
        json!({ "id": "pr-tool", "expected_head_sha": HEAD }),
        &repo,
        user,
        &RedactContext::default(),
        Some(Arc::new(Gate)),
    )
    .await
    .unwrap();

    let merged: PullRequestRecord = repo.get("pr-tool").await.unwrap().unwrap();
    assert_eq!(merged.state, PrState::Merged);
    assert_eq!(merged.ci_status, "PASSED");
    assert_eq!(merged.review_status, "APPROVED");
    assert_eq!(status(&repo, TASK).await, TaskStatus::Merged);

    set_status(&repo, TASK, TaskStatus::Queued).await;
    let (_tmp, ws) = workspace();
    poll(&repo, &ws, &Forge::default()).await;
    assert_eq!(status(&repo, TASK).await, TaskStatus::Queued);
}

#[tokio::test]
async fn an_approval_through_the_tools_records_the_review_that_merge_reads() {
    let repo = db().await;
    let mut open = pull("pr-tool", TASK, 7, PrState::Open);
    open.review_status = "CHANGES_REQUESTED".into();
    open.open_review_issues = Some(2);
    repo.put(open).await.unwrap();
    let user = Actor {
        kind: ActorKind::User,
        id: "me".into(),
    };

    call_tool_with_gate(
        "foundry_pr_approve",
        json!({ "id": "pr-tool" }),
        &repo,
        user,
        &RedactContext::default(),
        None,
    )
    .await
    .unwrap();

    let reviews: Vec<ReviewCycleRecord> = repo.list().await.unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].head_sha, HEAD);
    assert_eq!(reviews[0].verdict, ReviewVerdict::Pass);
    let approved: PullRequestRecord = repo.get("pr-tool").await.unwrap().unwrap();
    assert_eq!(approved.review_status, "APPROVED");
    assert_eq!(approved.open_review_issues, Some(0));
}
