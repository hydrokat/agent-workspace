#![cfg(unix)]

mod common;

use common::TempDir;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tandem::foundry::orchestrator::vcs_poller::VcsPoller;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{
    PrState, PullRequestRecord, RunnerType, TaskRecord, TaskStatus, VcsProvider as DbProvider,
    WorkerRunRecord,
};
use tandem::foundry::store::repo::Repo;
use tandem::prs::remote::Remote;
use tandem::prs::{
    self, CiFailureKind, CiStatus, CliRun, CliRunner, Runners, StateFilter, VcsProvider, gh,
};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const NEW_SHA: &str = "fedcba9876543210fedcba9876543210fedcba98";
const BRANCH: &str = "foundry/sprint-s-001-p-001-t-001";
const OTHER: &str = "foundry/sprint-s-001-p-001-t-002";

fn init_repo(path: &Path, origin: &str) {
    std::fs::create_dir_all(path).unwrap();
    for args in [vec!["init", "-q"], vec!["remote", "add", "origin", origin]] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(path)
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    }
}

fn workspace(github: usize, gitlab: usize) -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let ws = tmp.path().join("ws");
    init_repo(&ws, "git@github.com:o/ws.git");
    std::fs::create_dir_all(ws.join("codebase-symlinks")).unwrap();
    let link = |name: String, origin: &str| {
        let target = tmp.path().join(&name);
        init_repo(&target, origin);
        std::os::unix::fs::symlink(&target, ws.join("codebase-symlinks").join(&name)).unwrap();
    };
    for n in 0..github.saturating_sub(1) {
        link(format!("gh{n}"), "git@github.com:o/x.git");
    }
    for n in 0..gitlab {
        link(format!("gl{n}"), "git@gitlab.corp.example:g/r.git");
    }
    (tmp, ws)
}

fn ok(body: Value) -> Result<CliRun, tandem::prs::RunError> {
    Ok(CliRun {
        code: 0,
        stdout: body.to_string(),
        stderr: String::new(),
    })
}

fn gh_pr(number: u64, branch: &str, sha: &str, state: &str, checks: Value) -> Value {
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
        "statusCheckRollup": checks,
        "headRefName": branch,
        "headRefOid": sha
    })
}

fn green() -> Value {
    json!([{"status": "COMPLETED", "conclusion": "SUCCESS"}])
}

fn gh_run(id: u64, sha: &str, status: &str, conclusion: Option<&str>) -> Value {
    json!({
        "databaseId": id,
        "status": status,
        "conclusion": conclusion,
        "url": format!("https://github.com/o/ws/actions/runs/{id}"),
        "headSha": sha,
        "headBranch": BRANCH
    })
}

fn gl_mr(iid: u64, branch: &str, sha: &str) -> Value {
    json!({
        "iid": iid,
        "title": format!("MR {iid}"),
        "author": {"username": "dev"},
        "state": "opened",
        "draft": false,
        "web_url": format!("https://gitlab.corp.example/g/r/-/merge_requests/{iid}"),
        "created_at": "2026-12-01T00:00:00.000Z",
        "closed_at": null,
        "merged_at": null,
        "sha": sha,
        "source_branch": branch
    })
}

fn gl_pipeline(id: u64, sha: &str, status: &str) -> Value {
    json!({
        "id": id,
        "status": status,
        "ref": OTHER,
        "sha": sha,
        "web_url": format!("https://gitlab.corp.example/g/r/-/pipelines/{id}")
    })
}

fn task(id: &str, branch: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: Some("p-001-demo".into()),
        sprint: Some("s-001".into()),
        code: id.into(),
        title: id.into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status: TaskStatus::Coding,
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

type Db = Repo<FakeFoundryDb>;

async fn db_with_tasks() -> Db {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(task("t-001", BRANCH)).await.unwrap();
    repo.put(task("t-002", OTHER)).await.unwrap();
    repo
}

async fn pulls(repo: &Db) -> Vec<PullRequestRecord> {
    let mut all: Vec<PullRequestRecord> = repo.list().await.unwrap();
    all.sort_by_key(|p| (p.provider as u8, p.pr_number));
    all
}

#[derive(Clone, Default)]
struct World {
    gh_open: Arc<Mutex<Vec<Value>>>,
    gh_closed: Arc<Mutex<Vec<Value>>>,
    gh_runs: Arc<Mutex<Vec<Value>>>,
    gl_open: Arc<Mutex<Vec<Value>>>,
    gl_pipelines: Arc<Mutex<Vec<Value>>>,
    gl_jobs: Arc<Mutex<Vec<Value>>>,
    calls: Arc<AtomicUsize>,
}

impl World {
    fn set(slot: &Arc<Mutex<Vec<Value>>>, items: Vec<Value>) {
        *slot.lock().unwrap() = items;
    }

    fn runners(&self) -> Runners {
        let w = self.clone();
        let gh: CliRunner = Arc::new(move |_cwd, args| {
            w.calls.fetch_add(1, Ordering::SeqCst);
            let has = |s: &str| args.iter().any(|a| a == s);
            let body = match (args[0].as_str(), args[1].as_str()) {
                ("pr", "list") if has("open") => w.gh_open.lock().unwrap().clone(),
                ("pr", "list") if has("closed") => w.gh_closed.lock().unwrap().clone(),
                ("pr", "list") => vec![],
                ("run", "list") => w.gh_runs.lock().unwrap().clone(),
                other => panic!("unexpected gh {other:?}"),
            };
            ok(Value::Array(body))
        });
        let w = self.clone();
        let glab: CliRunner = Arc::new(move |_cwd, args| {
            w.calls.fetch_add(1, Ordering::SeqCst);
            let body = match args[0].as_str() {
                "mr" if args.iter().any(|a| a == "--closed" || a == "--merged") => vec![],
                "mr" => w.gl_open.lock().unwrap().clone(),
                "ci" => w.gl_pipelines.lock().unwrap().clone(),
                "api" => w.gl_jobs.lock().unwrap().clone(),
                other => panic!("unexpected glab {other}"),
            };
            ok(Value::Array(body))
        });
        Runners { gh, glab }
    }
}

fn poller(repo: &Db, ws: &Path, world: &World) -> VcsPoller<FakeFoundryDb> {
    VcsPoller::new(repo.clone(), ws.to_path_buf(), world.runners())
}

#[test]
fn gh_run_list_classifies_conclusions() {
    let remote = Remote {
        provider: VcsProvider::GitHub,
        host: "github.com".into(),
    };
    let mut foreign = gh_run(9, SHA, "completed", Some("success"));
    foreign["url"] = json!("https://evil.example/run/9");
    let runs = json!([
        gh_run(1, SHA, "completed", Some("failure")),
        gh_run(2, SHA, "completed", Some("startup_failure")),
        gh_run(3, SHA, "completed", Some("timed_out")),
        gh_run(4, SHA, "completed", Some("action_required")),
        gh_run(5, SHA, "completed", Some("success")),
        gh_run(6, SHA, "completed", Some("cancelled")),
        gh_run(7, SHA, "in_progress", None),
        gh_run(8, SHA, "queued", None),
        foreign,
    ]);
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    let runner: CliRunner = Arc::new(move |_cwd, args| {
        log.lock().unwrap().push(args.join(" "));
        ok(runs.clone())
    });
    let items = gh::list_ci_runs(Path::new("."), &remote, Some(BRANCH), &runner).unwrap();

    let got: Vec<(CiStatus, Option<CiFailureKind>)> =
        items.iter().map(|r| (r.status, r.failure)).collect();
    assert_eq!(
        got,
        vec![
            (CiStatus::Failed, Some(CiFailureKind::CodeDefect)),
            (CiStatus::Failed, Some(CiFailureKind::RunnerInfra)),
            (CiStatus::Failed, Some(CiFailureKind::RunnerInfra)),
            (CiStatus::Failed, Some(CiFailureKind::RunnerInfra)),
            (CiStatus::Passed, None),
            (CiStatus::Canceled, None),
            (CiStatus::Running, None),
            (CiStatus::Pending, None),
            (CiStatus::Passed, None),
        ]
    );
    assert_eq!(items[0].provider, VcsProvider::GitHub);
    assert_eq!(items[0].external_run_id, "1");
    assert_eq!(items[0].head_sha.as_deref(), Some(SHA));
    assert_eq!(items[0].conclusion.as_deref(), Some("failure"));
    assert_eq!(items[8].url, "", "a foreign run URL is dropped");
    let call = seen.lock().unwrap()[0].clone();
    assert!(call.starts_with("run list --branch foundry/sprint-s-001-p-001-t-001"));
    assert!(call.contains("--json databaseId,status,conclusion,url,headSha,headBranch"));
}

#[test]
fn branch_name_flag_injection_rejected() {
    let remote = Remote {
        provider: VcsProvider::GitHub,
        host: "github.com".into(),
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let runner: CliRunner = Arc::new(move |_c, _a| {
        counter.fetch_add(1, Ordering::SeqCst);
        ok(json!([]))
    });
    for branch in ["--repo=evil/x", "-R", "a b", "a\nb", "", "x..y"] {
        assert_eq!(
            gh::list_ci_runs(Path::new("."), &remote, Some(branch), &runner),
            Err("invalid_input"),
            "{branch:?}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn polling_tracks_foundry_prs_from_both_providers() {
    let (_t, ws) = workspace(1, 1);
    let repo = db_with_tasks().await;
    let world = World::default();
    World::set(&world.gh_open, vec![gh_pr(1, BRANCH, SHA, "OPEN", green())]);
    World::set(&world.gl_open, vec![gl_mr(2, OTHER, SHA)]);
    World::set(&world.gl_pipelines, vec![gl_pipeline(70, SHA, "failed")]);

    let report = poller(&repo, &ws, &world).poll_once().await.unwrap();
    assert_eq!(report.repos_polled, 2);
    assert_eq!(report.prs_tracked, 2);

    let all = pulls(&repo).await;
    let github = all
        .iter()
        .find(|p| p.provider == DbProvider::Github)
        .unwrap();
    assert_eq!(github.pr_number, 1);
    assert_eq!(github.task.as_deref(), Some("t-001"));
    assert_eq!(github.head_branch, BRANCH);
    assert_eq!(github.head_sha, SHA);
    assert_eq!(github.state, PrState::Open);
    assert_eq!(github.ci_status, "PASSED");
    assert_eq!(github.review_status, "PENDING");
    assert_eq!(github.staging_status, "PENDING");

    let gitlab = all
        .iter()
        .find(|p| p.provider == DbProvider::Gitlab)
        .unwrap();
    assert_eq!(gitlab.pr_number, 2);
    assert_eq!(gitlab.task.as_deref(), Some("t-002"));
    assert_eq!(gitlab.ci_status, "FAILED");
}

#[tokio::test]
async fn polling_ignores_prs_that_are_not_foundry_work() {
    let (_t, ws) = workspace(1, 0);
    let repo = db_with_tasks().await;
    let world = World::default();
    World::set(
        &world.gh_open,
        vec![
            gh_pr(1, "feature/mine", SHA, "OPEN", green()),
            gh_pr(2, "foundry/sprint-s-009-integration", SHA, "OPEN", green()),
        ],
    );
    poller(&repo, &ws, &world).poll_once().await.unwrap();

    let all = pulls(&repo).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].pr_number, 2);
    assert_eq!(all[0].task, None, "a sprint branch belongs to no one task");
}

#[tokio::test]
async fn polling_is_idempotent_and_keeps_the_integrators_verdicts() {
    let (_t, ws) = workspace(1, 0);
    let repo = db_with_tasks().await;
    let world = World::default();
    World::set(&world.gh_open, vec![gh_pr(1, BRANCH, SHA, "OPEN", green())]);
    let poller = poller(&repo, &ws, &world);
    poller.poll_once().await.unwrap();

    let id = pulls(&repo).await[0].id.clone();
    repo.update::<PullRequestRecord>(&id, |pr| {
        pr.review_status = "APPROVED".into();
        pr.staging_status = "PASSED".into();
        pr.review_rounds = 2;
        pr.open_review_issues = Some(0);
    })
    .await
    .unwrap();

    poller.poll_once().await.unwrap();
    assert_eq!(pulls(&repo).await.len(), 1);
    let after = &pulls(&repo).await[0];
    assert_eq!(after.review_status, "APPROVED");
    assert_eq!(after.staging_status, "PASSED");
    assert_eq!(
        (after.review_rounds, after.open_review_issues),
        (2, Some(0))
    );

    World::set(
        &world.gh_open,
        vec![gh_pr(
            1,
            BRANCH,
            NEW_SHA,
            "OPEN",
            json!([{"status": "IN_PROGRESS"}]),
        )],
    );
    poller.poll_once().await.unwrap();
    let moved = &pulls(&repo).await[0];
    assert_eq!(moved.head_sha, NEW_SHA);
    assert_eq!(moved.ci_status, "PENDING");
    assert_eq!(
        moved.review_status, "OUTDATED",
        "a new commit voids the approval"
    );
    assert_eq!(moved.staging_status, "PENDING");
    assert_eq!(moved.open_review_issues, None);
}

#[tokio::test]
async fn a_pr_that_leaves_the_open_list_is_recorded_as_merged() {
    let (_t, ws) = workspace(1, 0);
    let repo = db_with_tasks().await;
    let world = World::default();
    World::set(&world.gh_open, vec![gh_pr(1, BRANCH, SHA, "OPEN", green())]);
    let poller = poller(&repo, &ws, &world);
    poller.poll_once().await.unwrap();

    World::set(&world.gh_open, vec![]);
    World::set(
        &world.gh_closed,
        vec![gh_pr(1, BRANCH, SHA, "MERGED", green())],
    );
    poller.poll_once().await.unwrap();
    assert_eq!(pulls(&repo).await[0].state, PrState::Merged);

    let before = world.calls.load(Ordering::SeqCst);
    poller.poll_once().await.unwrap();
    assert_eq!(
        world.calls.load(Ordering::SeqCst) - before,
        1,
        "settled PRs are not looked up again"
    );
}

#[tokio::test]
async fn ci_runs_for_the_current_head_become_worker_runs() {
    let (_t, ws) = workspace(1, 1);
    let repo = db_with_tasks().await;
    let world = World::default();
    World::set(&world.gh_open, vec![gh_pr(1, BRANCH, SHA, "OPEN", green())]);
    World::set(
        &world.gh_runs,
        vec![
            gh_run(11, SHA, "completed", Some("startup_failure")),
            gh_run(10, NEW_SHA, "completed", Some("success")),
        ],
    );
    World::set(&world.gl_open, vec![gl_mr(2, OTHER, SHA)]);
    World::set(&world.gl_pipelines, vec![gl_pipeline(70, SHA, "failed")]);
    World::set(
        &world.gl_jobs,
        vec![
            json!({"status": "failed", "failure_reason": "script_failure", "allow_failure": false}),
        ],
    );
    let poller = poller(&repo, &ws, &world);
    poller.poll_once().await.unwrap();
    poller.poll_once().await.unwrap();

    let runs: Vec<WorkerRunRecord> = repo.list().await.unwrap();
    assert_eq!(
        runs.len(),
        2,
        "one per provider, no duplicates, no stale head"
    );
    let github = runs
        .iter()
        .find(|r| r.runner_type == RunnerType::GithubActions)
        .unwrap();
    assert_eq!(github.task, "t-001");
    assert_eq!(github.sprint.as_deref(), Some("s-001"));
    assert_eq!(github.external_run_id.as_deref(), Some("11"));
    assert_eq!(github.status, "FAILED");
    assert_eq!(github.failure_kind.as_deref(), Some("RUNNER_INFRA"));
    let gitlab = runs
        .iter()
        .find(|r| r.runner_type == RunnerType::GitlabCi)
        .unwrap();
    assert_eq!(gitlab.task, "t-002");
    assert_eq!(gitlab.failure_kind.as_deref(), Some("CODE_DEFECT"));
}

#[tokio::test]
async fn poller_respects_concurrency_cap_and_backoff() {
    let (_t, ws) = workspace(1, 6);
    let repo = db_with_tasks().await;
    let active = Arc::new(Mutex::new((0usize, 0usize)));
    let probe = active.clone();
    let failing = Arc::new(AtomicUsize::new(0));
    let attempts = failing.clone();
    let glab: CliRunner = Arc::new(move |_c, _a| {
        {
            let mut g = probe.lock().unwrap();
            g.0 += 1;
            g.1 = g.1.max(g.0);
        }
        std::thread::sleep(Duration::from_millis(60));
        probe.lock().unwrap().0 -= 1;
        attempts.fetch_add(1, Ordering::SeqCst);
        Ok(CliRun {
            code: 1,
            stdout: String::new(),
            stderr: "boom".into(),
        })
    });
    let world = World::default();
    let runners = Runners {
        gh: world.runners().gh,
        glab,
    };
    let poller = VcsPoller::new(repo, ws, runners);

    let first = poller.poll_once().await.unwrap();
    let peak = active.lock().unwrap().1;
    assert!((2..=4).contains(&peak), "peak {peak}");
    assert_eq!(first.unavailable.len(), 6);
    let after_first = failing.load(Ordering::SeqCst);
    assert_eq!(after_first, 6);

    let second = poller.poll_once().await.unwrap();
    assert_eq!(second.repos_skipped, 6);
    assert_eq!(failing.load(Ordering::SeqCst), after_first, "backed off");

    poller.poll_once().await.unwrap();
    assert!(failing.load(Ordering::SeqCst) > after_first, "tried again");
}

#[tokio::test]
async fn a_failing_repository_does_not_stop_the_others() {
    let (_t, ws) = workspace(1, 1);
    let repo = db_with_tasks().await;
    let world = World::default();
    World::set(&world.gh_open, vec![gh_pr(1, BRANCH, SHA, "OPEN", green())]);
    let runners = Runners {
        gh: world.runners().gh,
        glab: Arc::new(|_c, _a| Err(tandem::prs::RunError::NotFound)),
    };
    let report = VcsPoller::new(repo.clone(), ws, runners)
        .poll_once()
        .await
        .unwrap();
    assert_eq!(report.prs_tracked, 1);
    assert_eq!(report.unavailable.len(), 1);
    assert_eq!(report.unavailable[0].1, "glab_missing");
}

#[test]
fn mixed_workspaces_list_both_providers_with_the_old_fields_intact() {
    let (_t, ws) = workspace(1, 1);
    let world = World::default();
    World::set(&world.gh_open, vec![gh_pr(1, BRANCH, SHA, "OPEN", green())]);
    World::set(&world.gl_open, vec![gl_mr(2, OTHER, SHA)]);
    let result = prs::list_with(&ws, StateFilter::Open, None, &world.runners()).unwrap();

    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["schema"], 1);
    let providers: Vec<&Value> = value["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["prs"][0]["provider"])
        .collect();
    assert_eq!(providers, vec!["github", "gitlab"]);
    for repo in value["repos"].as_array().unwrap() {
        for key in [
            "number",
            "title",
            "author",
            "state",
            "is_draft",
            "url",
            "created_at",
            "closed_at",
            "merged_at",
            "checks",
        ] {
            assert!(repo["prs"][0].get(key).is_some(), "missing {key}");
        }
    }
    assert_eq!(value["repos"][0]["prs"][0]["head_branch"], BRANCH);
}
