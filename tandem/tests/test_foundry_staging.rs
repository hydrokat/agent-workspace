#![cfg(unix)]

mod common;

use common::TempDir;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tandem::factory::model::FactorySettings;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::orchestrator::staging::{
    MAX_TIMEOUT_SECS, StagingConfig, StagingError, StagingStatus, StagingTarget, StagingVerifier,
    validate_config,
};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};

const PR: &str = "pr-github-7-aaaaaaaa";
const SPRINT: &str = "s-001-demo";

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    verifier: StagingVerifier<FakeFoundryDb>,
}

fn script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new();
    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join("repo")).unwrap();
    let factory = bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(PullRequestRecord {
        id: PR.into(),
        task: Some("t-001".into()),
        provider: VcsProvider::Github,
        pr_number: 7,
        url: "https://github.com/o/r/pull/7".into(),
        head_branch: "foundry/sprint-s-001-demo-t-001".into(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
        ci_status: "PASSED".into(),
        review_status: "APPROVED".into(),
        staging_status: "PENDING".into(),
        state: PrState::Open,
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
    })
    .await
    .unwrap();
    repo.put(SprintRecord {
        id: SPRINT.into(),
        file_path: "sprints/s-001/sprint.md".into(),
        content_hash: "h".into(),
        status: "open".into(),
        progress_pct: 0.0,
        is_hotfix: false,
        staging_url: None,
        synced_at: 0.0,
    })
    .await
    .unwrap();
    let verifier = StagingVerifier::new(repo.clone(), factory, root.join("repo"));
    Fixture {
        _tmp: tmp,
        root,
        repo,
        verifier,
    }
}

fn config(argv: Vec<String>, url: Option<&str>, timeout_secs: u64) -> StagingConfig {
    StagingConfig {
        argv,
        staging_url: url.map(String::from),
        timeout_secs,
    }
}

fn target() -> StagingTarget {
    StagingTarget {
        pr_id: PR.into(),
        sprint_id: Some(SPRINT.into()),
    }
}

async fn pr(repo: &Repo<FakeFoundryDb>) -> PullRequestRecord {
    repo.get(PR).await.unwrap().unwrap()
}

#[tokio::test]
async fn without_a_staging_config_nothing_runs_and_nothing_blocks() {
    let fx = fixture().await;
    let outcome = fx.verifier.verify(None, &target()).await.unwrap();
    assert_eq!(outcome.status, StagingStatus::NotConfigured);
    assert_eq!(pr(&fx.repo).await.staging_status, "NOT_CONFIGURED");
    assert!(fx.repo.list::<WorkerRunRecord>().await.unwrap().is_empty());
    assert_eq!(FactorySettings::default().staging, None);
}

#[tokio::test]
async fn the_verifier_reads_the_staging_table_of_the_factory_config() {
    let fx = fixture().await;
    let none = FactoryConfig::default();
    let outcome = fx
        .verifier
        .verify_configured(&none, &target())
        .await
        .unwrap();
    assert_eq!(outcome.status, StagingStatus::NotConfigured);

    let cmd = script(&fx.root, "smoke", "echo 'version: 2.0.0'\nexit 0");
    let text = format!("[staging]\nprobe_argv = [{cmd:?}]\ntimeout_secs = 30\n");
    let configured = FactoryConfig::parse(&text).unwrap();
    let outcome = fx
        .verifier
        .verify_configured(&configured, &target())
        .await
        .unwrap();
    assert_eq!(outcome.status, StagingStatus::Ok);
    assert_eq!(outcome.version.as_deref(), Some("2.0.0"));
    assert_eq!(pr(&fx.repo).await.staging_status, "PASSED");
}

#[tokio::test]
async fn a_passing_smoke_test_is_recorded_for_the_pr_the_sprint_and_the_run() {
    let fx = fixture().await;
    let cmd = script(
        &fx.root,
        "smoke",
        "echo checking\necho 'version: 1.4.2'\nexit 0",
    );
    let cfg = config(vec![cmd], Some("https://staging.example.test"), 30);
    let outcome = fx.verifier.verify(Some(&cfg), &target()).await.unwrap();

    assert_eq!(outcome.status, StagingStatus::Ok);
    assert_eq!(outcome.version.as_deref(), Some("1.4.2"));
    assert_eq!(pr(&fx.repo).await.staging_status, "PASSED");
    let sprint: SprintRecord = fx.repo.get(SPRINT).await.unwrap().unwrap();
    assert_eq!(
        sprint.staging_url.as_deref(),
        Some("https://staging.example.test")
    );

    let runs: Vec<WorkerRunRecord> = fx.repo.list().await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "OK");
    assert_eq!(runs[0].task, "t-001");
    assert_eq!(runs[0].external_run_id.as_deref(), Some("1.4.2"));
    assert_eq!(runs[0].runner_type, RunnerType::LocalWorktree);
    let audits: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    assert!(audits.iter().any(|a| a.action == "staging.verified"));
}

#[tokio::test]
async fn a_verdict_for_a_replaced_head_is_not_applied_to_the_new_one() {
    let fx = fixture().await;
    let started = fx.root.join("started");
    let cmd = script(
        &fx.root,
        "smoke",
        &format!("touch '{}'\nsleep 1\nexit 0", started.display()),
    );
    let cfg = config(vec![cmd], Some("https://staging.example.test"), 30);
    let target = target();
    let push = async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        fx.repo
            .update::<PullRequestRecord>(PR, |p| p.head_sha = "f".repeat(40))
            .await
            .unwrap();
    };

    let (result, ()) = tokio::join!(fx.verifier.verify(Some(&cfg), &target), push);

    assert!(matches!(result, Err(StagingError::HeadMoved)), "{result:?}");
    assert_eq!(pr(&fx.repo).await.staging_status, "PENDING");
    let sprint: SprintRecord = fx.repo.get(SPRINT).await.unwrap().unwrap();
    assert_eq!(sprint.staging_url, None);
}

#[tokio::test]
async fn a_failing_smoke_test_marks_failed_and_keeps_the_old_url() {
    let fx = fixture().await;
    let cmd = script(&fx.root, "smoke", "echo down >&2\nexit 3");
    let cfg = config(vec![cmd], Some("https://staging.example.test"), 30);
    let outcome = fx.verifier.verify(Some(&cfg), &target()).await.unwrap();
    assert_eq!(outcome.status, StagingStatus::Failed);
    assert_eq!(pr(&fx.repo).await.staging_status, "FAILED");
    let sprint: SprintRecord = fx.repo.get(SPRINT).await.unwrap().unwrap();
    assert_eq!(sprint.staging_url, None);
    let runs: Vec<WorkerRunRecord> = fx.repo.list().await.unwrap();
    assert_eq!(runs[0].status, "FAILED");
}

#[tokio::test]
async fn a_missing_command_fails_without_leaking_its_path() {
    let fx = fixture().await;
    let cfg = config(vec!["/nonexistent/smoke-binary".into()], None, 30);
    let outcome = fx.verifier.verify(Some(&cfg), &target()).await.unwrap();
    assert_eq!(outcome.status, StagingStatus::Failed);
    let dump = serde_json::to_string(&fx.repo.list::<AuditRecord>().await.unwrap()).unwrap();
    assert!(!dump.contains("nonexistent"));
}

#[tokio::test]
async fn staging_timeout_kills_child_and_marks_failed() {
    let fx = fixture().await;
    let pid_file = fx.root.join("pid");
    let cmd = script(
        &fx.root,
        "slow",
        &format!("echo $$ > '{}'\nexec sleep 30", pid_file.display()),
    );
    let cfg = config(vec![cmd], None, 1);
    let started = Instant::now();
    let outcome = fx.verifier.verify(Some(&cfg), &target()).await.unwrap();

    assert_eq!(outcome.status, StagingStatus::Timeout);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(pr(&fx.repo).await.staging_status, "TIMEOUT");
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let alive = Command::new("kill")
        .args(["-0", pid.trim()])
        .output()
        .unwrap()
        .status
        .success();
    assert!(!alive, "the child must be killed and reaped");
}

#[test]
fn staging_rejects_shell_wrappers_and_empty_argv() {
    for argv in [
        vec![],
        vec![String::new()],
        vec!["sh".to_string(), "-c".into(), "curl x".into()],
        vec!["/bin/bash".to_string(), "-c".into(), "x".into()],
        vec!["env".to_string(), "sh".into()],
        vec!["cmd.exe".to_string(), "/c".into(), "x".into()],
        vec!["./smoke".to_string(), "a\nb".into()],
    ] {
        assert!(
            validate_config(&config(argv.clone(), None, 30)).is_err(),
            "{argv:?}"
        );
    }
    assert!(validate_config(&config(vec!["./smoke".into(), "--quick".into()], None, 30)).is_ok());
}

#[test]
fn only_https_or_local_urls_are_accepted() {
    let with_url = |url: &str| validate_config(&config(vec!["./smoke".into()], Some(url), 30));
    for ok in [
        "https://staging.example.test",
        "https://staging.example.test:8443/health",
        "http://localhost",
        "http://localhost:3000/health",
        "http://127.0.0.1:8080",
    ] {
        assert!(with_url(ok).is_ok(), "{ok}");
    }
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ftp://staging.example.test",
        "http://staging.example.test",
        "http://localhost.evil.example",
        "http://localhost@evil.example",
        "https://user:pass@staging.example.test",
        "https://staging.example.test/a b",
        "https://staging.example.test/\u{1b}[31m",
        "",
    ] {
        assert!(with_url(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_timeout_has_a_floor_and_a_ceiling() {
    for secs in [0, MAX_TIMEOUT_SECS + 1] {
        assert!(validate_config(&config(vec!["./smoke".into()], None, secs)).is_err());
    }
    assert!(validate_config(&config(vec!["./smoke".into()], None, MAX_TIMEOUT_SECS)).is_ok());
}

#[tokio::test]
async fn an_invalid_config_runs_nothing_and_changes_nothing() {
    let fx = fixture().await;
    let cfg = config(
        vec!["sh".into(), "-c".into(), "touch pwned".into()],
        None,
        30,
    );
    assert!(fx.verifier.verify(Some(&cfg), &target()).await.is_err());
    assert!(!fx.root.join("repo").join("pwned").exists());
    assert_eq!(pr(&fx.repo).await.staging_status, "PENDING");
}

#[tokio::test]
async fn staging_log_is_redacted_and_0600() {
    let fx = fixture().await;
    let secret = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let cmd = script(&fx.root, "smoke", &format!("echo 'token {secret}'\nexit 0"));
    let cfg = config(vec![cmd], None, 30);
    fx.verifier.verify(Some(&cfg), &target()).await.unwrap();

    let runs: Vec<WorkerRunRecord> = fx.repo.list().await.unwrap();
    let log = PathBuf::from(runs[0].log_path.clone().expect("log path"));
    assert!(log.starts_with(fx.root.join(".factory").join("logs")));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains(&secret), "{text}");
    assert!(text.contains("token"));
    let mode = std::fs::metadata(&log).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn an_unknown_pull_request_is_an_error() {
    let fx = fixture().await;
    let cfg = config(vec!["./smoke".into()], None, 30);
    let missing = StagingTarget {
        pr_id: "pr-nope".into(),
        sprint_id: None,
    };
    assert!(fx.verifier.verify(Some(&cfg), &missing).await.is_err());
}

#[test]
fn the_config_round_trips_through_the_factory_settings() {
    let settings = FactorySettings {
        staging: Some(config(
            vec!["./smoke".into()],
            Some("https://s.example.test"),
            60,
        )),
        ..FactorySettings::default()
    };
    let json = serde_json::to_string(&settings).unwrap();
    let back: FactorySettings = serde_json::from_str(&json).unwrap();
    assert_eq!(back.staging, settings.staging);
    let none = serde_json::to_string(&FactorySettings::default()).unwrap();
    assert!(
        !none.contains("staging"),
        "an unset staging config is not written"
    );
}
