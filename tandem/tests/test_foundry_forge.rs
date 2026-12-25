//! One contract for every forge: `MockForge` in memory, and `GhCli` and
//! `GlabCli` against stub `gh` and `glab` scripts that record their argv and
//! answer with recorded JSON. Push and fetch go to a real bare remote.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tandem::factory::broker::git::{AllowedGitSubcommand, GitError, run_git, run_git_with_config};
use tandem::foundry::config::{FactoryConfig, Forge};
use tandem::foundry::forge::gh::GhCli;
use tandem::foundry::forge::glab::GlabCli;
use tandem::foundry::forge::mock::{ForgeCall, MockForge};
use tandem::foundry::forge::*;
use tandem::foundry::git::HARDENED_CONFIG;
use tandem::foundry::git::worktrees::GitRunner;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{Actor, ActorKind, AuditRecord};
use tandem::foundry::store::repo::Repo;
use tandem::prs::gated_merge::{MergeError, MergeGateEvidence, StagingGate};
use tandem::prs::remote::Remote;
use tandem::prs::runner::command_runner;
use tandem::prs::{CiFailureKind, CiStatus, VcsProvider};

const BRANCH: &str = "foundry/sprint-s-030/t-001";
const TOKEN: &str = "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
const LOG: &str = "test\tthread 'login' panicked: assertion failed: left == right";

struct Fixture {
    root: PathBuf,
    head: String,
    old_head: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn remote(&self) -> PathBuf {
        self.root.join("remote.git")
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository at a new commit (the request's head) on top of `trunk` (the
/// deployed commit), with a bare `origin` that serves the head as both forges'
/// request refs.
fn fixture() -> Fixture {
    let root =
        std::env::temp_dir().join(format!("foundry-forge-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let repo = root.join("repo");
    let remote = root.join("remote.git");
    fs::create_dir_all(&repo).unwrap();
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
    git(&repo, &["init", "-q", "-b", "trunk"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-qm", "first"]);
    let old_head = git(&repo, &["rev-parse", "HEAD"]);
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "trunk"]);
    git(&repo, &["switch", "-qc", "work"]);
    fs::write(repo.join("a.txt"), "b\n").unwrap();
    git(&repo, &["commit", "-qam", "login"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    git(
        &repo,
        &[
            "push",
            "-q",
            "origin",
            "HEAD:refs/pull/7/head",
            "HEAD:refs/merge-requests/7/head",
        ],
    );
    Fixture {
        root,
        head,
        old_head,
    }
}

/// The hardened git, except that it may reach the bare remote on local disk.
struct LocalGit;

impl GitRunner for LocalGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError> {
        let config: Vec<&str> = HARDENED_CONFIG
            .iter()
            .copied()
            .filter(|s| *s != "protocol.file.allow=never")
            .collect();
        run_git_with_config(&config, subcommand, args, cwd, Duration::from_secs(15))
    }
}

/// `printf '%s ' "$@"` with every byte but a letter or digit made `_`, cut to
/// 120: the name of the stub's answer file for one argv.
fn key(args: &[&str]) -> String {
    let joined: String = args.iter().map(|a| format!("{a} ")).collect();
    joined
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                b as char
            } else {
                '_'
            }
        })
        .take(120)
        .collect()
}

const STUB: &str = r#"#!/bin/sh
d="$0.d"
for a in "$@"; do printf '%s\037' "$a"; done >> "$d/calls"
printf '\036' >> "$d/calls"
k=$(printf '%s ' "$@" | tr -c 'A-Za-z0-9' '_' | cut -c1-120)
k2=$(printf '%s ' "$1" "$2" | tr -c 'A-Za-z0-9' '_' | cut -c1-120)
for f in "$d/ok/$k" "$d/ok/$k2"; do
  if [ -f "$f" ]; then cat "$f"; exit 0; fi
done
for f in "$d/err/$k" "$d/err/$k2"; do
  if [ -f "$f" ]; then cat "$f" >&2; exit 1; fi
done
echo "no stub answer for: $*" >&2
exit 1
"#;

/// A stub CLI at `<root>/bin/<name>`, answering from `<name>.d/{ok,err}/<key>`.
struct Stub {
    bin: PathBuf,
}

impl Stub {
    fn new(root: &Path, name: &str) -> Self {
        let bin = root.join("bin").join(name);
        let data = bin.with_extension("d");
        fs::create_dir_all(data.join("ok")).unwrap();
        fs::create_dir_all(data.join("err")).unwrap();
        fs::write(&bin, STUB).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(data.join("calls"), "").unwrap();
        Self { bin }
    }

    fn data(&self) -> PathBuf {
        self.bin.with_extension("d")
    }

    fn ok(&self, args: &[&str], stdout: impl AsRef<[u8]>) {
        fs::write(self.data().join("ok").join(key(args)), stdout).unwrap();
    }

    fn err(&self, args: &[&str], stderr: &str) {
        fs::write(self.data().join("err").join(key(args)), stderr).unwrap();
    }

    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.data().join("calls"))
            .unwrap()
            .split('\u{1e}')
            .filter(|c| !c.is_empty())
            .map(|c| {
                c.split('\u{1f}')
                    .filter(|a| !a.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    }

    fn runner(&self) -> tandem::prs::runner::CliRunner {
        command_runner(self.bin.clone(), Duration::from_secs(10), 2 * 1024 * 1024)
    }
}

/// What the contract needs to see of a forge beyond its return values.
trait Harness {
    type F: ForgeClient;
    fn forge(&self) -> &Self::F;
    fn fx(&self) -> &Fixture;
    fn provider(&self) -> VcsProvider;
    /// Everything the forge sent out, as text.
    fn sent(&self) -> String;
    /// Each merge command sent, as text.
    fn merges(&self) -> Vec<String>;
    fn pushed(&self, branch: &str) -> bool;
}

fn remote_has(fx: &Fixture, branch: &str) -> bool {
    let out = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .current_dir(fx.remote())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim() == fx.head
}

struct MockHarness {
    fx: Fixture,
    forge: MockForge,
}

impl Harness for MockHarness {
    type F = MockForge;
    fn forge(&self) -> &MockForge {
        &self.forge
    }
    fn fx(&self) -> &Fixture {
        &self.fx
    }
    fn provider(&self) -> VcsProvider {
        VcsProvider::GitHub
    }
    fn sent(&self) -> String {
        format!("{:?}", self.forge.calls())
    }
    fn merges(&self) -> Vec<String> {
        self.forge
            .merge_calls()
            .iter()
            .map(|c| format!("{c:?}"))
            .collect()
    }
    fn pushed(&self, branch: &str) -> bool {
        self.forge.calls().contains(&ForgeCall::Push {
            branch: branch.into(),
        })
    }
}

fn check(id: &str, name: &str, status: CiStatus) -> Check {
    Check {
        id: id.into(),
        run_id: "101".into(),
        name: name.into(),
        workflow: "ci".into(),
        status,
        conclusion: Some(
            if status == CiStatus::Failed {
                "failure"
            } else {
                "success"
            }
            .into(),
        ),
        failure: (status == CiStatus::Failed).then_some(CiFailureKind::CodeDefect),
        started_at: Some("2026-12-23T10:00:00Z".into()),
        completed_at: Some("2026-12-23T10:02:00Z".into()),
        url: format!("https://github.com/example/repo/actions/runs/101/job/{id}"),
    }
}

fn mock_harness() -> MockHarness {
    let fx = fixture();
    let forge = MockForge::new().with_next_number(7);
    forge.set_branch_head(BRANCH, &fx.head);
    forge.set_merge_state(
        7,
        MergeState {
            open: true,
            draft: false,
            mergeable: Mergeable::Conflicts,
            blocked: true,
            review: ReviewDecision::Required,
            head_sha: fx.head.clone(),
        },
    );
    forge.set_checks(
        &fx.head,
        vec![
            check("1001", "build", CiStatus::Passed),
            check("1002", "test", CiStatus::Failed),
        ],
    );
    forge.set_log("1002", &format!("{LOG}\nGITHUB_TOKEN={TOKEN}\n"));
    forge.refuse_merge(MergeError::Cli("gh_failed"));
    forge.set_deploy(
        "deploy",
        "trunk",
        DeployRun {
            id: "201".into(),
            status: CiStatus::Passed,
            head_sha: Some(fx.old_head.clone()),
            url: "https://github.com/example/repo/actions/runs/201".into(),
        },
    );
    MockHarness { fx, forge }
}

struct CliHarness<F: ForgeClient> {
    fx: Fixture,
    stub: Stub,
    forge: F,
    provider: VcsProvider,
}

impl<F: ForgeClient> Harness for CliHarness<F> {
    type F = F;
    fn forge(&self) -> &F {
        &self.forge
    }
    fn fx(&self) -> &Fixture {
        &self.fx
    }
    fn provider(&self) -> VcsProvider {
        self.provider
    }
    fn sent(&self) -> String {
        format!("{:?}", self.stub.calls())
    }
    fn merges(&self) -> Vec<String> {
        self.stub
            .calls()
            .into_iter()
            .filter(|c| c.get(1).is_some_and(|a| a == "merge"))
            .map(|c| c.join(" "))
            .collect()
    }
    fn pushed(&self, branch: &str) -> bool {
        remote_has(&self.fx, branch)
    }
}

fn gh_harness() -> CliHarness<GhCli<LocalGit>> {
    let fx = fixture();
    let stub = Stub::new(&fx.root, "gh");
    let (h, old) = (fx.head.clone(), fx.old_head.clone());
    let url = "https://github.com/example/repo/pull/7";
    stub.ok(&["pr", "create"], format!("Creating pull request\n{url}\n"));
    stub.ok(
        &["pr", "view", "7", "--json", "number,url,headRefOid"],
        json!({"number": 7, "url": url, "headRefOid": h}).to_string(),
    );
    stub.ok(&["pr", "review"], "");
    stub.ok(
        &["run", "list", "--commit", &h, "--limit", "20", "--json", "databaseId,workflowName,status,conclusion,url"],
        json!([{"databaseId": 101, "workflowName": "ci", "status": "completed", "conclusion": "failure", "url": "https://github.com/example/repo/actions/runs/101"}]).to_string(),
    );
    let job = |id: u64, name: &str, conclusion: &str| {
        json!({"databaseId": id, "name": name, "status": "completed", "conclusion": conclusion,
               "startedAt": "2026-12-23T10:00:00Z", "completedAt": "2026-12-23T10:02:00Z",
               "url": format!("https://github.com/example/repo/actions/runs/101/job/{id}")})
    };
    stub.ok(
        &["run", "view", "101", "--json", "jobs"],
        json!({"jobs": [job(1001, "build", "success"), job(1002, "test", "failure")]}).to_string(),
    );
    stub.ok(
        &["run", "view", "101", "--log-failed"],
        format!("{LOG}\nGITHUB_TOKEN={TOKEN}\n"),
    );
    stub.ok(&["run", "rerun", "101", "--failed"], "");
    stub.ok(
        &["pr", "view", "7", "--json", "state,isDraft,mergeable,mergeStateStatus,reviewDecision,headRefOid"],
        json!({"state": "OPEN", "isDraft": false, "mergeable": "CONFLICTING", "mergeStateStatus": "BLOCKED", "reviewDecision": "REVIEW_REQUIRED", "headRefOid": h}).to_string(),
    );
    stub.ok(
        &["pr", "view", "7", "--json", "headRefOid,state,isDraft"],
        json!({"headRefOid": h, "state": "OPEN", "isDraft": false}).to_string(),
    );
    stub.err(
        &["pr", "merge"],
        "GraphQL: Base branch policy prohibits the merge. (mergePullRequest)",
    );
    stub.ok(
        &["run", "list", "--workflow=deploy", "--branch", "trunk", "--limit", "1", "--json", "databaseId,status,conclusion,headSha,url"],
        json!([{"databaseId": 201, "status": "completed", "conclusion": "success", "headSha": old, "url": "https://github.com/example/repo/actions/runs/201"}]).to_string(),
    );
    let remote = Remote {
        provider: VcsProvider::GitHub,
        host: "github.com".into(),
    };
    let forge = GhCli::new(fx.repo(), remote, stub.runner(), stub.runner(), LocalGit);
    CliHarness {
        fx,
        stub,
        forge,
        provider: VcsProvider::GitHub,
    }
}

fn glab_harness() -> CliHarness<GlabCli<LocalGit>> {
    let fx = fixture();
    let stub = Stub::new(&fx.root, "glab");
    let (h, old) = (fx.head.clone(), fx.old_head.clone());
    let base = "https://gitlab.example.com/example/repo";
    stub.ok(&["mr", "create"], format!("Creating merge request for {BRANCH} into trunk\n\n!7 Add login\n {base}/-/merge_requests/7\n"));
    stub.ok(
        &["mr", "view", "7", "--output", "json"],
        json!({"iid": 7, "web_url": format!("{base}/-/merge_requests/7"), "sha": h, "state": "opened", "draft": false,
               "has_conflicts": true, "detailed_merge_status": "not_approved"}).to_string(),
    );
    stub.ok(&["mr", "note"], "");
    stub.ok(
        &["api", &format!("projects/:id/pipelines?sha={h}&per_page=1")],
        json!([{"id": 301, "status": "failed", "sha": h}]).to_string(),
    );
    let job = |id: u64, name: &str, stage: &str, status: &str| {
        json!({"id": id, "name": name, "stage": stage, "status": status,
               "failure_reason": if status == "failed" { "script_failure" } else { "" },
               "allow_failure": false, "started_at": "2026-12-23T10:00:00Z", "finished_at": "2026-12-23T10:02:00Z",
               "web_url": format!("{base}/-/jobs/{id}")})
    };
    stub.ok(
        &["api", "projects/:id/pipelines/301/jobs?per_page=100"],
        json!([
            job(3001, "build", "ci", "success"),
            job(3002, "test", "ci", "failed")
        ])
        .to_string(),
    );
    stub.ok(
        &["api", "projects/:id/jobs/3002/trace"],
        format!("{LOG}\nCI_JOB_TOKEN={TOKEN}\n"),
    );
    stub.ok(
        &[
            "api",
            "--method",
            "POST",
            "projects/:id/pipelines/301/retry",
        ],
        "{}",
    );
    stub.err(
        &["mr", "merge"],
        "ERROR: 405 Method Not Allowed: the merge is blocked by a protected branch rule",
    );
    stub.ok(
        &["api", "projects/:id/pipelines?ref=trunk&per_page=1"],
        json!([{"id": 401, "status": "success", "sha": old}]).to_string(),
    );
    stub.ok(
        &["api", "projects/:id/pipelines/401/jobs?per_page=100"],
        json!([job(4001, "deploy", "deploy", "success")]).to_string(),
    );
    let remote = Remote {
        provider: VcsProvider::GitLab,
        host: "gitlab.example.com".into(),
    };
    let forge = GlabCli::new(fx.repo(), remote, stub.runner(), stub.runner(), LocalGit);
    CliHarness {
        fx,
        stub,
        forge,
        provider: VcsProvider::GitLab,
    }
}

fn request(head: &str, title: String, body: String) -> CreatePrRequest {
    CreatePrRequest {
        head: head.into(),
        base: "trunk".into(),
        title,
        body,
        draft: false,
    }
}

async fn contract<H: Harness>(h: H) {
    let forge = h.forge();
    let fx = h.fx();
    let label = format!("{:?}", h.provider());

    for bad in [
        "main",
        "--force",
        "+foundry/sprint-s-030/t-001",
        "foundry/other/t-001",
        "foundry/sprint-s-030/t-001:refs/heads/main",
    ] {
        assert_eq!(
            forge.push_branch(&fx.repo(), bad),
            Err(ForgeError::InvalidInput("branch")),
            "{label}: {bad}"
        );
    }
    forge.push_branch(&fx.repo(), BRANCH).unwrap();
    assert!(h.pushed(BRANCH), "{label}: pushed");

    let bad = request("main", "x".into(), String::new());
    assert_eq!(
        forge.create_pr(&bad),
        Err(ForgeError::InvalidInput("branch"))
    );
    let bad = request(BRANCH, " \n ".into(), String::new());
    assert_eq!(
        forge.create_pr(&bad),
        Err(ForgeError::InvalidInput("title"))
    );
    let pr = forge
        .create_pr(&request(
            BRANCH,
            format!("Add login {TOKEN}"),
            format!("Closes t-001.\n\nkey: {TOKEN}"),
        ))
        .unwrap();
    assert_eq!(
        (pr.number, pr.head_sha.as_str()),
        (7, fx.head.as_str()),
        "{label}"
    );
    assert!(pr.url.ends_with("/7"), "{label}: {}", pr.url);

    assert_eq!(
        forge.fetch_pr_ref(7).unwrap(),
        fx.head,
        "{label}: fetched head"
    );
    assert_eq!(
        forge.fetch_pr_ref(0),
        Err(ForgeError::InvalidInput("request number"))
    );

    let review = ReviewPayload {
        verdict: ReviewVerdict::RequestChanges,
        body: format!("Fix the login test. {TOKEN}"),
    };
    forge.post_review(7, &review).unwrap();
    let sent = h.sent();
    assert!(!sent.contains(TOKEN), "{label}: a token was sent: {sent}");
    for text in [
        "Add login",
        "Closes t-001.",
        "Foundry review: changes requested",
        "Fix the login test.",
    ] {
        assert!(sent.contains(text), "{label}: {text} not sent");
    }

    let checks = forge.list_checks(&fx.head).unwrap();
    let seen: Vec<(&str, &str, CiStatus)> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.workflow.as_str(), c.status))
        .collect();
    assert_eq!(
        seen,
        [
            ("build", "ci", CiStatus::Passed),
            ("test", "ci", CiStatus::Failed)
        ],
        "{label}"
    );
    let failed = &checks[1];
    assert_eq!(failed.failure, Some(CiFailureKind::CodeDefect), "{label}");
    assert!(
        failed.url.contains("/jobs/") || failed.url.contains("/job/"),
        "{label}: {}",
        failed.url
    );
    assert_eq!(
        failed.started_at.as_deref(),
        Some("2026-12-23T10:00:00Z"),
        "{label}"
    );
    let summary = forge.poll_ci(&fx.head).unwrap();
    assert_eq!(
        summary,
        CiSummary {
            status: CiStatus::Failed,
            failure: Some(CiFailureKind::CodeDefect),
            total: 2,
            failed: 1
        },
        "{label}"
    );
    assert_eq!(
        forge.list_checks("--upload-pack=x"),
        Err(ForgeError::InvalidInput("head commit"))
    );

    let log = forge.fetch_failed_ci_logs(&fx.head).unwrap();
    assert!(
        log.contains("assertion failed: left == right"),
        "{label}: {log}"
    );
    assert!(
        !log.contains(TOKEN),
        "{label}: the token reached the log: {log}"
    );
    assert_eq!(forge.rerun_failed_ci(&fx.head).unwrap(), 1, "{label}");

    let state = forge.merge_state(7).unwrap();
    assert_eq!(
        state,
        MergeState {
            open: true,
            draft: false,
            mergeable: Mergeable::Conflicts,
            blocked: true,
            review: ReviewDecision::Required,
            head_sha: fx.head.clone()
        },
        "{label}"
    );

    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let evidence = |head: &str| MergeGateEvidence {
        provider: h.provider(),
        pr_number: 7,
        head_sha: head.into(),
        review_rounds: 1,
        open_review_issues: 0,
        ci_status: CiStatus::Passed,
        staging_status: StagingGate::NotConfigured,
    };
    assert_eq!(
        forge.merge_pr(&repo, &evidence(&fx.old_head)).await,
        Err(ForgeError::HeadMoved),
        "{label}"
    );
    let mut failing = evidence(&fx.head);
    failing.ci_status = CiStatus::Failed;
    assert!(
        matches!(
            forge.merge_pr(&repo, &failing).await,
            Err(ForgeError::Merge(MergeError::GatesNotMet(_)))
        ),
        "{label}"
    );
    assert!(
        h.merges().is_empty(),
        "{label}: merged without a matching head and passing gates"
    );
    let refused = forge.merge_pr(&repo, &evidence(&fx.head)).await;
    assert!(
        matches!(refused, Err(ForgeError::Merge(MergeError::Cli(_)))),
        "{label}: {refused:?}"
    );
    let merges = h.merges();
    assert_eq!(
        merges.len(),
        1,
        "{label}: a refused merge is not retried: {merges:?}"
    );
    assert!(
        merges[0].contains(&fx.head),
        "{label}: the merge names its head: {merges:?}"
    );
    assert!(!merges[0].contains("--admin"), "{label}");

    let deploy = forge
        .poll_deploy_workflow("deploy", "trunk")
        .unwrap()
        .expect("a deploy run");
    assert_eq!(
        (deploy.status, deploy.head_sha.as_deref()),
        (CiStatus::Passed, Some(fx.old_head.as_str())),
        "{label}"
    );
    assert_eq!(
        forge.poll_deploy_workflow("--x", "trunk"),
        Err(ForgeError::InvalidInput("workflow"))
    );
    assert_eq!(
        forge.poll_deploy_workflow("deploy", "-b"),
        Err(ForgeError::InvalidInput("base branch"))
    );
}

#[tokio::test]
async fn mock_forge_meets_the_contract() {
    contract(mock_harness()).await;
}

#[tokio::test]
async fn gh_cli_meets_the_contract() {
    contract(gh_harness()).await;
}

#[tokio::test]
async fn glab_cli_meets_the_contract() {
    contract(glab_harness()).await;
}

#[tokio::test]
async fn a_failed_request_lookup_is_not_merged() {
    let h = gh_harness();
    let gone = h.fx.root.join("bin/gh.d/ok").join(key(&[
        "pr",
        "view",
        "7",
        "--json",
        "headRefOid,state,isDraft",
    ]));
    fs::write(
        &gone,
        json!({"headRefOid": h.fx.head, "state": "OPEN", "isDraft": true}).to_string(),
    )
    .unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let evidence = MergeGateEvidence {
        provider: VcsProvider::GitHub,
        pr_number: 7,
        head_sha: h.fx.head.clone(),
        review_rounds: 1,
        open_review_issues: 0,
        ci_status: CiStatus::Passed,
        staging_status: StagingGate::Passed,
    };
    assert_eq!(
        h.forge.merge_pr(&repo, &evidence).await,
        Err(ForgeError::Merge(MergeError::NotMergeable))
    );
    assert!(h.merges().is_empty());
    let wrong = MergeGateEvidence {
        provider: VcsProvider::GitLab,
        ..evidence
    };
    assert_eq!(
        h.forge.merge_pr(&repo, &wrong).await,
        Err(ForgeError::InvalidInput("provider"))
    );
}

#[test]
fn only_a_foundry_branch_is_pushed_by_refspec() {
    let dir = std::env::temp_dir();
    for args in [
        vec!["origin", "HEAD:refs/heads/main"],
        vec!["origin", "+HEAD:refs/heads/foundry/sprint-s-030/t-001"],
        vec![
            "--force",
            "origin",
            "HEAD:refs/heads/foundry/sprint-s-030/t-001",
        ],
        vec![
            "origin",
            "HEAD:refs/heads/foundry/sprint-s-030/t-001",
            "--force",
        ],
        vec!["upstream", "HEAD:refs/heads/foundry/sprint-s-030/t-001"],
    ] {
        assert!(
            matches!(
                run_git(
                    AllowedGitSubcommand::Push,
                    &args,
                    &dir,
                    Duration::from_secs(5)
                ),
                Err(GitError::Refused { .. })
            ),
            "{args:?}"
        );
    }
}

#[test]
fn long_text_is_capped_and_a_log_keeps_its_end() {
    let forge = MockForge::new();
    let body = "b".repeat(MAX_POST_BYTES + 10_000);
    let title = "t".repeat(1_000);
    forge.create_pr(&request(BRANCH, title, body)).unwrap();
    let Some(ForgeCall::CreatePr { title, body, .. }) = forge.calls().pop() else {
        panic!()
    };
    assert_eq!(body.len(), MAX_POST_BYTES);
    assert_eq!(title.chars().count(), 256);

    let log = format!(
        "{}\nGITHUB_TOKEN={TOKEN}\nEND OF FAILURE",
        "x".repeat(MAX_LOG_BYTES)
    );
    let kept = inbound_log(&log);
    assert!(kept.len() <= MAX_LOG_BYTES);
    assert!(kept.ends_with("END OF FAILURE"));
    assert!(!kept.contains(TOKEN));
    assert_eq!(
        inbound_log("é".repeat(MAX_LOG_BYTES).as_str()).len() % 2,
        0,
        "cut on a character boundary"
    );
}

#[test]
fn ci_summary_puts_a_failure_first_and_reads_no_checks_as_pending() {
    let summary = |statuses: &[CiStatus]| {
        let checks: Vec<Check> = statuses
            .iter()
            .enumerate()
            .map(|(i, s)| check(&i.to_string(), "job", *s))
            .collect();
        summarize(&checks).status
    };
    assert_eq!(summary(&[]), CiStatus::Pending);
    assert_eq!(
        summary(&[CiStatus::Passed, CiStatus::Running]),
        CiStatus::Running
    );
    assert_eq!(
        summary(&[CiStatus::Running, CiStatus::Failed]),
        CiStatus::Failed
    );
    assert_eq!(
        summary(&[CiStatus::Passed, CiStatus::Canceled]),
        CiStatus::Canceled
    );
    assert_eq!(
        summary(&[CiStatus::Passed, CiStatus::Passed]),
        CiStatus::Passed
    );
}

#[test]
fn the_forge_comes_from_config_or_origin() {
    let fx = fixture();
    let repo = fx.repo();
    assert_eq!(
        select(&FactoryConfig::default(), &repo),
        Err(ForgeError::InvalidInput("origin")),
        "a local-disk origin"
    );
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://gitlab.example.com/example/repo.git",
        ],
    );
    let auto = select(&FactoryConfig::default(), &repo).unwrap();
    assert_eq!(
        auto,
        Remote {
            provider: VcsProvider::GitLab,
            host: "gitlab.example.com".into()
        }
    );
    let config = FactoryConfig {
        forge: Forge::Github,
        ..FactoryConfig::default()
    };
    assert_eq!(
        select(&config, &repo).unwrap().provider,
        VcsProvider::GitHub
    );
}

#[tokio::test]
async fn every_audited_call_is_recorded_before_it_runs() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let forge = Arc::new(MockForge::new());
    forge.fail("push_branch", ForgeError::Cli("gh_failed"));
    let actor = Actor {
        kind: ActorKind::System,
        id: "delivery".into(),
    };
    let audited = AuditedForge::new(repo.clone(), forge.clone(), actor);

    let pushed = audited
        .call("push_branch", BRANCH, json!({ "branch": BRANCH }), |f| {
            f.push_branch(Path::new("."), BRANCH)
        })
        .await;

    assert_eq!(pushed, Err(ForgeError::Cli("gh_failed")));
    let audits = repo.list::<AuditRecord>().await.unwrap();
    let audit = audits
        .iter()
        .find(|a| a.action == "forge.push_branch")
        .expect("audited");
    assert_eq!(audit.subject, BRANCH);
    assert_eq!(
        forge.calls(),
        [ForgeCall::Push {
            branch: BRANCH.into()
        }]
    );
}
