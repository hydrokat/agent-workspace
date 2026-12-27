use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tandem::foundry::orchestrator::integrator::{
    CiDecision, Integrator, IntegratorConfig, IntegratorError, JOB_CAP, ReviewFinding,
    ReviewOutcome, Work, check_job_duration, prunable_artifacts, validate_reboot_cmd,
};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::prs::gated_merge::{
    ForceMergeAck, MergeError, MergeGate, MergeGateEvidence, MergeTarget, StagingGate,
    execute_auto_merge, execute_force_merge,
};
use tandem::prs::remote::Remote;
use tandem::prs::{CiFailureKind, CiRunItem, CiStatus, CliRun, CliRunner, RunError};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_SHA: &str = "fedcba9876543210fedcba9876543210fedcba98";
const PR: &str = "pr-github-7-aaaaaaaa";

type Db = Repo<FakeFoundryDb>;
type Calls = Arc<Mutex<Vec<Vec<String>>>>;

fn new_db() -> Db {
    Repo::new(Arc::new(FakeFoundryDb::new()))
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    }
}

fn no_env(_: &str) -> Option<String> {
    None
}

fn remote(provider: tandem::prs::VcsProvider) -> Remote {
    Remote {
        provider,
        host: "github.com".into(),
    }
}

fn evidence() -> MergeGateEvidence {
    MergeGateEvidence {
        provider: tandem::prs::VcsProvider::GitHub,
        pr_number: 7,
        head_sha: SHA.into(),
        review_rounds: 2,
        open_review_issues: 0,
        ci_status: CiStatus::Passed,
        staging_status: StagingGate::Passed,
    }
}

fn gitlab_evidence() -> MergeGateEvidence {
    MergeGateEvidence {
        provider: tandem::prs::VcsProvider::GitLab,
        ..evidence()
    }
}

fn merge_runner(live_sha: &str, state: &str, draft: bool) -> (CliRunner, Calls) {
    let calls: Calls = Arc::default();
    let log = calls.clone();
    let live = live_sha.to_string();
    let state = state.to_string();
    let runner: CliRunner = Arc::new(move |_cwd, args| {
        log.lock().unwrap().push(args.to_vec());
        let body = match (args[0].as_str(), args[1].as_str()) {
            ("pr", "view") => json!({"headRefOid": live, "state": state, "isDraft": draft}),
            ("mr", "view") => json!({"sha": live, "state": "opened", "draft": draft}),
            ("pr" | "mr", "merge") => json!({}),
            other => panic!("unexpected {other:?}"),
        };
        Ok(CliRun {
            code: 0,
            stdout: body.to_string(),
            stderr: String::new(),
        })
    });
    (runner, calls)
}

fn merged(calls: &Calls) -> bool {
    calls.lock().unwrap().iter().any(|c| c[1] == "merge")
}

async fn audits(repo: &Db) -> Vec<AuditRecord> {
    let mut all: Vec<AuditRecord> = repo.list().await.unwrap();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all
}

fn actions(records: &[AuditRecord]) -> Vec<&str> {
    records.iter().map(|a| a.action.as_str()).collect()
}

#[tokio::test]
async fn github_auto_merge_is_bound_to_the_reviewed_head() {
    let repo = new_db();
    let (runner, calls) = merge_runner(SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let receipt = execute_auto_merge(&repo, &target, &evidence(), &runner)
        .await
        .unwrap();

    assert_eq!((receipt.pr_number, receipt.head_sha.as_str()), (7, SHA));
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls[0],
        ["pr", "view", "7", "--json", "headRefOid,state,isDraft"]
    );
    assert_eq!(
        calls[1],
        ["pr", "merge", "7", "--squash", "--match-head-commit", SHA]
    );
    assert!(calls.iter().flatten().all(|a| !a.starts_with("--auto")));
}

#[tokio::test]
async fn gitlab_auto_merge_turns_gitlab_auto_merge_off() {
    let repo = new_db();
    let (runner, calls) = merge_runner(SHA, "opened", false);
    let remote = remote(tandem::prs::VcsProvider::GitLab);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    execute_auto_merge(&repo, &target, &gitlab_evidence(), &runner)
        .await
        .unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(calls[0], ["mr", "view", "7", "--output", "json"]);
    assert_eq!(
        calls[1],
        [
            "mr",
            "merge",
            "7",
            "--squash",
            "--sha",
            SHA,
            "--yes",
            "--auto-merge=false"
        ]
    );
}

#[tokio::test]
async fn auto_merge_records_gate_evidence() {
    let repo = new_db();
    let (runner, _) = merge_runner(SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    execute_auto_merge(&repo, &target, &evidence(), &runner)
        .await
        .unwrap();

    let records = audits(&repo).await;
    assert_eq!(
        actions(&records),
        ["merge.auto_executed", "merge.completed"]
    );
    let details = &records[0].details;
    assert_eq!(details["head_sha"], SHA);
    assert_eq!(details["pr_number"], 7);
    assert_eq!(details["review_rounds"], 2);
    assert_eq!(details["open_review_issues"], 0);
    assert_eq!(details["ci_status"], "passed");
    assert_eq!(details["staging_status"], "passed");
    assert_eq!(details["evidence_digest"].as_str().unwrap().len(), 64);
}

#[tokio::test]
async fn auto_merge_fails_closed_on_sha_mismatch() {
    let repo = new_db();
    let (runner, calls) = merge_runner(OTHER_SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let result = execute_auto_merge(&repo, &target, &evidence(), &runner).await;
    assert_eq!(result.unwrap_err(), MergeError::ShaMismatch);
    assert!(!merged(&calls));
    assert!(actions(&audits(&repo).await).contains(&"merge.refused"));
}

#[tokio::test]
async fn auto_merge_refuses_a_closed_or_draft_request() {
    for (state, draft) in [("CLOSED", false), ("MERGED", false), ("OPEN", true)] {
        let repo = new_db();
        let (runner, calls) = merge_runner(SHA, state, draft);
        let remote = remote(tandem::prs::VcsProvider::GitHub);
        let target = MergeTarget {
            repo: Path::new("."),
            remote: &remote,
        };
        let result = execute_auto_merge(&repo, &target, &evidence(), &runner).await;
        assert_eq!(
            result.unwrap_err(),
            MergeError::NotMergeable,
            "{state} {draft}"
        );
        assert!(!merged(&calls));
    }
}

#[tokio::test]
async fn auto_merge_refused_with_open_review_or_red_ci() {
    let cases: Vec<(MergeGateEvidence, MergeGate)> = vec![
        (
            MergeGateEvidence {
                review_rounds: 0,
                ..evidence()
            },
            MergeGate::Review,
        ),
        (
            MergeGateEvidence {
                open_review_issues: 1,
                ..evidence()
            },
            MergeGate::Review,
        ),
        (
            MergeGateEvidence {
                ci_status: CiStatus::Failed,
                ..evidence()
            },
            MergeGate::Ci,
        ),
        (
            MergeGateEvidence {
                ci_status: CiStatus::Pending,
                ..evidence()
            },
            MergeGate::Ci,
        ),
        (
            MergeGateEvidence {
                ci_status: CiStatus::Manual,
                ..evidence()
            },
            MergeGate::Ci,
        ),
        (
            MergeGateEvidence {
                staging_status: StagingGate::Failed,
                ..evidence()
            },
            MergeGate::Staging,
        ),
        (
            MergeGateEvidence {
                staging_status: StagingGate::Timeout,
                ..evidence()
            },
            MergeGate::Staging,
        ),
        (
            MergeGateEvidence {
                staging_status: StagingGate::Pending,
                ..evidence()
            },
            MergeGate::Staging,
        ),
    ];
    for (bad, gate) in cases {
        let repo = new_db();
        let (runner, calls) = merge_runner(SHA, "OPEN", false);
        let remote = remote(tandem::prs::VcsProvider::GitHub);
        let target = MergeTarget {
            repo: Path::new("."),
            remote: &remote,
        };
        let result = execute_auto_merge(&repo, &target, &bad, &runner).await;
        assert_eq!(result.unwrap_err(), MergeError::GatesNotMet(vec![gate]));
        assert!(calls.lock().unwrap().is_empty(), "no CLI may run: {gate:?}");
        let records = audits(&repo).await;
        assert_eq!(actions(&records), ["merge.refused"]);
        assert_eq!(records[0].details["unmet"], json!([gate]));
    }
}

#[tokio::test]
async fn staging_that_is_not_configured_does_not_block_a_merge() {
    let repo = new_db();
    let (runner, calls) = merge_runner(SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let ok = MergeGateEvidence {
        staging_status: StagingGate::NotConfigured,
        ..evidence()
    };
    execute_auto_merge(&repo, &target, &ok, &runner)
        .await
        .unwrap();
    assert!(merged(&calls));
}

#[tokio::test]
async fn cli_flag_injection_rejected() {
    for (sha, number) in [
        ("--admin", 7),
        ("0123456789abcdef0123456789abcdef0123456", 7),
        ("0123456789abcdef0123456789abcdef0123456g", 7),
        ("", 7),
        (SHA, 0),
    ] {
        let repo = new_db();
        let (runner, calls) = merge_runner(SHA, "OPEN", false);
        let remote = remote(tandem::prs::VcsProvider::GitHub);
        let target = MergeTarget {
            repo: Path::new("."),
            remote: &remote,
        };
        let bad = MergeGateEvidence {
            head_sha: sha.into(),
            pr_number: number,
            ..evidence()
        };
        let result = execute_auto_merge(&repo, &target, &bad, &runner).await;
        assert!(
            matches!(result, Err(MergeError::InvalidInput(_))),
            "{sha:?} {number}"
        );
        assert!(calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn cli_failures_become_coarse_errors_without_their_output() {
    let repo = new_db();
    let runner: CliRunner = Arc::new(|_c, args| {
        if args[1] == "view" {
            return Ok(CliRun {
                code: 0,
                stdout: json!({"headRefOid": SHA, "state": "OPEN", "isDraft": false}).to_string(),
                stderr: String::new(),
            });
        }
        Ok(CliRun {
            code: 1,
            stdout: String::new(),
            stderr: "ghp_SECRET123 refused at /Users/someone/x".into(),
        })
    });
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let error = execute_auto_merge(&repo, &target, &evidence(), &runner)
        .await
        .unwrap_err();
    assert_eq!(error, MergeError::Cli("gh_failed"));
    let text = format!("{error} {error:?}");
    assert!(!text.contains("ghp_") && !text.contains("/Users/"));
    let dump = serde_json::to_string(
        &audits(&repo)
            .await
            .iter()
            .map(|a| &a.details)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!dump.contains("ghp_") && !dump.contains("/Users/"));
    assert_eq!(
        actions(&audits(&repo).await),
        ["merge.auto_executed", "merge.failed"]
    );

    let missing: CliRunner = Arc::new(|_c, _a| Err(RunError::NotFound));
    assert_eq!(
        execute_auto_merge(&repo, &target, &evidence(), &missing)
            .await
            .unwrap_err(),
        MergeError::Cli("gh_missing")
    );
}

fn failing_ci() -> MergeGateEvidence {
    MergeGateEvidence {
        ci_status: CiStatus::Failed,
        review_rounds: 0,
        ..evidence()
    }
}

fn ack(gates: Vec<MergeGate>) -> ForceMergeAck {
    ForceMergeAck {
        pr_number: 7,
        head_sha: SHA.into(),
        bypassed_gates: gates,
        acknowledged: true,
    }
}

#[tokio::test]
async fn agent_cannot_force_merge() {
    let repo = new_db();
    let (runner, calls) = merge_runner(SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let both = ack(vec![MergeGate::Review, MergeGate::Ci]);

    for actor in [
        agent(),
        Actor {
            kind: ActorKind::System,
            id: "integrator".into(),
        },
    ] {
        let result = execute_force_merge(
            &repo,
            &target,
            &failing_ci(),
            &actor,
            &both,
            &no_env,
            &runner,
        )
        .await;
        assert_eq!(result.unwrap_err(), MergeError::UserOnly);
    }

    let tagged = |name: &str| (name == "TANDEM_ROLE").then(|| "integrator".to_string());
    let result = execute_force_merge(
        &repo,
        &target,
        &failing_ci(),
        &user(),
        &both,
        &tagged,
        &runner,
    )
    .await;
    assert_eq!(result.unwrap_err(), MergeError::UserOnly);
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_force_merge_needs_an_acknowledgement_that_matches_what_is_bypassed() {
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let both = vec![MergeGate::Review, MergeGate::Ci];
    let bad_acks = vec![
        ForceMergeAck {
            acknowledged: false,
            ..ack(both.clone())
        },
        ForceMergeAck {
            pr_number: 8,
            ..ack(both.clone())
        },
        ForceMergeAck {
            head_sha: OTHER_SHA.into(),
            ..ack(both.clone())
        },
        ack(vec![MergeGate::Ci]),
        ack(vec![]),
    ];
    for bad in bad_acks {
        let repo = new_db();
        let (runner, calls) = merge_runner(SHA, "OPEN", false);
        let result = execute_force_merge(
            &repo,
            &target,
            &failing_ci(),
            &user(),
            &bad,
            &no_env,
            &runner,
        )
        .await;
        assert_eq!(result.unwrap_err(), MergeError::AckMismatch, "{bad:?}");
        assert!(calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn force_merge_records_bypassed_gates_audit() {
    let repo = new_db();
    let (runner, calls) = merge_runner(SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let receipt = execute_force_merge(
        &repo,
        &target,
        &failing_ci(),
        &user(),
        &ack(vec![MergeGate::Review, MergeGate::Ci]),
        &no_env,
        &runner,
    )
    .await
    .unwrap();
    assert_eq!(receipt.head_sha, SHA);
    assert_eq!(
        calls.lock().unwrap().last().unwrap(),
        &["pr", "merge", "7", "--squash", "--match-head-commit", SHA]
    );

    let records = audits(&repo).await;
    assert_eq!(
        actions(&records),
        ["merge.force_executed", "merge.completed"]
    );
    let forced = &records[0];
    assert_eq!(forced.actor, user());
    assert_eq!(forced.details["head_sha"], SHA);
    assert_eq!(forced.details["bypassed_gates"], json!(["review", "ci"]));
    assert_eq!(forced.details["acknowledged"], true);
}

#[tokio::test]
async fn a_force_merge_is_audited_before_the_merge_is_attempted() {
    let repo = new_db();
    let runner: CliRunner = Arc::new(|_c, args| {
        if args[1] == "view" {
            return Ok(CliRun {
                code: 0,
                stdout: json!({"headRefOid": SHA, "state": "OPEN", "isDraft": false}).to_string(),
                stderr: String::new(),
            });
        }
        Err(RunError::Timeout)
    });
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let result = execute_force_merge(
        &repo,
        &target,
        &failing_ci(),
        &user(),
        &ack(vec![MergeGate::Review, MergeGate::Ci]),
        &no_env,
        &runner,
    )
    .await;
    assert_eq!(result.unwrap_err(), MergeError::Cli("timeout"));
    assert_eq!(
        actions(&audits(&repo).await),
        ["merge.force_executed", "merge.failed"]
    );
}

#[tokio::test]
async fn a_force_merge_is_still_bound_to_the_head_the_user_saw() {
    let repo = new_db();
    let (runner, calls) = merge_runner(OTHER_SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    let result = execute_force_merge(
        &repo,
        &target,
        &failing_ci(),
        &user(),
        &ack(vec![MergeGate::Review, MergeGate::Ci]),
        &no_env,
        &runner,
    )
    .await;
    assert_eq!(result.unwrap_err(), MergeError::ShaMismatch);
    assert!(!merged(&calls));
}

fn task(id: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: Some("p-001".into()),
        sprint: Some("s-001".into()),
        code: id.into(),
        title: id.into(),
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
        branch_name: Some("foundry/sprint-s-001-t-001".into()),
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn pull(rounds: u32, open: Option<u32>, ci: &str, staging: &str) -> PullRequestRecord {
    PullRequestRecord {
        id: PR.into(),
        task: Some("t-001".into()),
        provider: VcsProvider::Github,
        pr_number: 7,
        url: "https://github.com/o/r/pull/7".into(),
        head_branch: "foundry/sprint-s-001-t-001".into(),
        head_sha: SHA.into(),
        ci_status: ci.into(),
        review_status: "PENDING".into(),
        staging_status: staging.into(),
        state: PrState::Open,
        review_rounds: rounds,
        open_review_issues: open,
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

async fn seeded() -> Db {
    let repo = new_db();
    repo.put(task("t-001", TaskStatus::PrOpen)).await.unwrap();
    repo.put(pull(0, None, "PASSED", "NOT_CONFIGURED"))
        .await
        .unwrap();
    repo
}

fn finding(id: &str, vague: bool, remediations: &[&str]) -> ReviewFinding {
    ReviewFinding {
        id: id.into(),
        text: format!("finding {id}"),
        remediations: remediations.iter().map(|s| s.to_string()).collect(),
        vague,
    }
}

fn integrator(repo: &Db) -> Integrator<FakeFoundryDb> {
    Integrator::new(repo.clone(), IntegratorConfig::default())
}

async fn pr(repo: &Db) -> PullRequestRecord {
    repo.get(PR).await.unwrap().unwrap()
}

async fn questions(repo: &Db) -> Vec<QuestionRecord> {
    repo.list().await.unwrap()
}

#[tokio::test]
async fn a_review_of_an_older_head_cannot_approve_the_new_one() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    repo.update::<PullRequestRecord>(PR, |p| {
        p.head_sha = OTHER_SHA.into();
        p.review_status = "PENDING".into();
        p.open_review_issues = None;
    })
    .await
    .unwrap();
    let before = pr(&repo).await;

    let error = integrator
        .review_round(PR, SHA, vec![finding("vague", true, &[])])
        .await
        .unwrap_err();

    assert!(matches!(error, IntegratorError::HeadMoved), "{error:?}");
    assert_eq!(pr(&repo).await, before);
    assert!(questions(&repo).await.is_empty());
    let evidence = integrator.merge_evidence(PR).await.unwrap();
    assert!(evidence.unmet().contains(&MergeGate::Review));
}

#[tokio::test]
async fn a_clean_review_approves_and_a_clear_finding_goes_back_to_a_worker() {
    let repo = seeded().await;
    let integrator = integrator(&repo);

    let outcome = integrator
        .review_round(PR, SHA, vec![finding("f1", false, &["rename it"])])
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ReviewOutcome::Remediate {
            findings: vec!["f1".into()]
        }
    );
    let after = pr(&repo).await;
    assert_eq!(
        (after.review_rounds, after.open_review_issues),
        (1, Some(1))
    );
    assert_eq!(after.review_status, "CHANGES_REQUESTED");
    let task: TaskRecord = repo.get("t-001").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Queued);
    let messages: Vec<AgentMessageRecord> = repo.list().await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].task.as_deref(), Some("t-001"));
    assert_eq!(messages[0].payload["findings"][0]["id"], "f1");
    assert!(questions(&repo).await.is_empty());

    let outcome = integrator.review_round(PR, SHA, vec![]).await.unwrap();
    assert_eq!(outcome, ReviewOutcome::Approved);
    let after = pr(&repo).await;
    assert_eq!(
        (after.review_rounds, after.open_review_issues),
        (2, Some(0))
    );
    assert_eq!(after.review_status, "APPROVED");
}

#[tokio::test]
async fn a_vague_or_multi_path_finding_asks_the_user_with_numbered_choices() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    let outcome = integrator
        .review_round(
            PR,
            SHA,
            vec![
                finding("vague", true, &[]),
                finding("fork", false, &["add a cache", "drop the loop"]),
                finding("clear", false, &["fix typo"]),
            ],
        )
        .await
        .unwrap();

    let ReviewOutcome::NeedsUser {
        question_ids,
        remediate,
    } = outcome
    else {
        panic!("expected a question");
    };
    assert_eq!(question_ids.len(), 2);
    assert_eq!(remediate, vec!["clear".to_string()]);

    let mut asked = questions(&repo).await;
    asked.sort_by(|a, b| a.prompt.cmp(&b.prompt));
    assert!(
        asked
            .iter()
            .all(|q| q.kind == QuestionKind::ReviewAmbiguity)
    );
    assert!(asked.iter().all(|q| q.status == QuestionStatus::Pending));
    let fork = asked.iter().find(|q| q.prompt.contains("fork")).unwrap();
    assert_eq!(fork.options, vec!["1. add a cache", "2. drop the loop"]);
    let vague = asked.iter().find(|q| q.prompt.contains("vague")).unwrap();
    assert_eq!(vague.options.len(), 2);
    assert!(vague.options.iter().all(|o| o.starts_with(['1', '2'])));

    let task: TaskRecord = repo.get("t-001").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::BlockedUser);
    let after = pr(&repo).await;
    assert_eq!(after.review_status, "BLOCKED_USER");
    assert_eq!(after.open_review_issues, Some(3));
}

#[tokio::test]
async fn auto_merge_refused_on_unresolved_ambiguity() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    integrator
        .review_round(PR, SHA, vec![finding("vague", true, &[])])
        .await
        .unwrap();
    repo.update::<PullRequestRecord>(PR, |p| p.open_review_issues = Some(0))
        .await
        .unwrap();

    let evidence = integrator.merge_evidence(PR).await.unwrap();
    assert!(
        evidence.open_review_issues >= 1,
        "the pending question counts"
    );
    assert_eq!(evidence.unmet(), vec![MergeGate::Review]);
}

#[tokio::test]
async fn evidence_fails_closed_when_the_review_is_stale_or_unknown() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    let unreviewed = integrator.merge_evidence(PR).await.unwrap();
    assert!(unreviewed.unmet().contains(&MergeGate::Review));

    repo.put(pull(3, None, "PASSED", "NOT_CONFIGURED"))
        .await
        .unwrap();
    let stale = integrator.merge_evidence(PR).await.unwrap();
    assert!(
        stale.unmet().contains(&MergeGate::Review),
        "rounds alone are not approval"
    );

    repo.put(pull(1, Some(0), "PASSED", "PASSED"))
        .await
        .unwrap();
    assert!(
        integrator
            .merge_evidence(PR)
            .await
            .unwrap()
            .unmet()
            .is_empty()
    );

    repo.put(pull(1, Some(0), "weird", "")).await.unwrap();
    let odd = integrator.merge_evidence(PR).await.unwrap();
    assert_eq!(odd.unmet(), vec![MergeGate::Ci, MergeGate::Staging]);

    let mut closed = pull(1, Some(0), "PASSED", "PASSED");
    closed.state = PrState::Merged;
    repo.put(closed).await.unwrap();
    assert!(integrator.merge_evidence(PR).await.is_err());
}

#[tokio::test]
async fn merge_for_user_merges_once_everything_is_green() {
    let repo = seeded().await;
    repo.put(pull(1, Some(0), "PASSED", "NOT_CONFIGURED"))
        .await
        .unwrap();
    let (runner, calls) = merge_runner(SHA, "OPEN", false);
    let remote = remote(tandem::prs::VcsProvider::GitHub);
    let target = MergeTarget {
        repo: Path::new("."),
        remote: &remote,
    };
    integrator(&repo)
        .merge_for_user(PR, &target, &runner)
        .await
        .unwrap();
    assert!(merged(&calls));
    assert_eq!(pr(&repo).await.state, PrState::Merged);
    let task: TaskRecord = repo.get("t-001").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Merged);

    let error = integrator(&repo)
        .merge_for_user(PR, &target, &runner)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        IntegratorError::Storage(_) | IntegratorError::NotOpen
    ));
}

fn run(status: CiStatus, failure: Option<CiFailureKind>, sha: &str) -> CiRunItem {
    CiRunItem {
        provider: tandem::prs::VcsProvider::GitHub,
        external_run_id: "9".into(),
        branch: "b".into(),
        head_sha: Some(sha.into()),
        status,
        conclusion: None,
        failure,
        url: String::new(),
    }
}

#[tokio::test]
async fn ci_states_that_need_no_action_are_left_alone() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    for (status, expected) in [
        (CiStatus::Passed, CiDecision::Green),
        (CiStatus::Running, CiDecision::Wait),
        (CiStatus::Pending, CiDecision::Wait),
        (CiStatus::Canceled, CiDecision::Wait),
    ] {
        let got = integrator
            .watch_ci(PR, &run(status, None, SHA), None)
            .await
            .unwrap();
        assert_eq!(got, expected, "{status:?}");
    }
    let stale = run(CiStatus::Failed, Some(CiFailureKind::CodeDefect), OTHER_SHA);
    assert_eq!(
        integrator.watch_ci(PR, &stale, None).await.unwrap(),
        CiDecision::Wait,
        "a run for an older commit is not about this head"
    );
}

#[tokio::test]
async fn a_code_failure_is_remediated_once_per_head_and_the_breaker_stops_the_loop() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    let failed = run(CiStatus::Failed, Some(CiFailureKind::CodeDefect), SHA);

    assert_eq!(
        integrator.watch_ci(PR, &failed, None).await.unwrap(),
        CiDecision::Remediate
    );
    assert_eq!(
        integrator.watch_ci(PR, &failed, None).await.unwrap(),
        CiDecision::Wait,
        "polling again must not count a second failure"
    );
    let task: TaskRecord = repo.get("t-001").await.unwrap().unwrap();
    assert_eq!((task.status, task.retry_count), (TaskStatus::Queued, 1));

    for (n, sha) in ["a", "b"].iter().enumerate() {
        let head = sha.repeat(40);
        repo.update::<PullRequestRecord>(PR, |p| p.head_sha = head.clone())
            .await
            .unwrap();
        let again = run(CiStatus::Failed, Some(CiFailureKind::CodeDefect), &head);
        let expected = if n == 0 {
            CiDecision::Remediate
        } else {
            CiDecision::CircuitBreaker
        };
        assert_eq!(
            integrator.watch_ci(PR, &again, None).await.unwrap(),
            expected
        );
    }
    let task: TaskRecord = repo.get("t-001").await.unwrap().unwrap();
    assert_eq!(
        (task.status, task.retry_count),
        (TaskStatus::BlockedUser, 3)
    );
    assert!(
        audits(&repo)
            .await
            .iter()
            .any(|a| a.action == "orchestrator.circuit_breaker")
    );
}

#[tokio::test]
async fn ci_runner_failure_pauses_instead_of_looping() {
    let repo = seeded().await;
    let integrator = integrator(&repo);
    let failed = run(CiStatus::Failed, Some(CiFailureKind::RunnerInfra), SHA);

    let CiDecision::Paused { question } = integrator.watch_ci(PR, &failed, None).await.unwrap()
    else {
        panic!("expected a pause");
    };
    let CiDecision::Paused { question: again } =
        integrator.watch_ci(PR, &failed, None).await.unwrap()
    else {
        panic!("expected a pause");
    };
    assert_eq!(question, again, "one card, not one per poll");

    let asked = questions(&repo).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].kind, QuestionKind::CiRunnerIssue);
    assert!(asked[0].prompt.contains("reboot"));
    let task: TaskRecord = repo.get("t-001").await.unwrap().unwrap();
    assert_eq!(
        task.retry_count, 0,
        "an infrastructure failure is not the task's fault"
    );
}

#[tokio::test]
async fn other_failures_ask_the_user_instead_of_guessing() {
    for failure in [
        Some(CiFailureKind::AuthOrQuota),
        Some(CiFailureKind::Unknown),
        None,
    ] {
        let repo = seeded().await;
        let failed = run(CiStatus::Failed, failure, SHA);
        let got = integrator(&repo).watch_ci(PR, &failed, None).await.unwrap();
        assert!(matches!(got, CiDecision::Paused { .. }), "{failure:?}");
    }
}

fn reboot_runner(
    code: i32,
) -> (
    tandem::foundry::orchestrator::integrator::RebootRunner,
    Calls,
) {
    let calls: Calls = Arc::default();
    let log = calls.clone();
    let runner: tandem::foundry::orchestrator::integrator::RebootRunner = Arc::new(move |argv| {
        log.lock().unwrap().push(argv.to_vec());
        Ok(CliRun {
            code,
            stdout: String::new(),
            stderr: String::new(),
        })
    });
    (runner, calls)
}

fn with_reboot(
    repo: &Db,
    runner: tandem::foundry::orchestrator::integrator::RebootRunner,
) -> Integrator<FakeFoundryDb> {
    let config = IntegratorConfig::new(Some(vec![
        "/usr/local/bin/reboot-runner".into(),
        "--host".into(),
        "ci-1".into(),
    ]))
    .unwrap();
    Integrator::new(repo.clone(), config).with_reboot_runner(runner)
}

#[tokio::test]
async fn frozen_runner_reboots_once_then_escalates_to_user() {
    let repo = seeded().await;
    let (runner, calls) = reboot_runner(0);
    let integrator = with_reboot(&repo, runner);
    let failed = run(CiStatus::Failed, Some(CiFailureKind::RunnerInfra), SHA);

    assert_eq!(
        integrator.watch_ci(PR, &failed, None).await.unwrap(),
        CiDecision::Rebooted
    );
    assert_eq!(
        calls.lock().unwrap()[0],
        ["/usr/local/bin/reboot-runner", "--host", "ci-1"]
    );
    assert!(questions(&repo).await.is_empty());

    let second = integrator.watch_ci(PR, &failed, None).await.unwrap();
    assert!(matches!(second, CiDecision::Paused { .. }));
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "never a second reboot for this head"
    );
    assert_eq!(questions(&repo).await[0].kind, QuestionKind::CiRunnerIssue);
}

#[tokio::test]
async fn runner_reboot_audited() {
    let repo = seeded().await;
    let (runner, _) = reboot_runner(0);
    let failed = run(CiStatus::Failed, Some(CiFailureKind::RunnerInfra), SHA);
    with_reboot(&repo, runner)
        .watch_ci(PR, &failed, None)
        .await
        .unwrap();
    let reboot = audits(&repo)
        .await
        .into_iter()
        .find(|a| a.action == "integrator.runner_reboot")
        .expect("audited");
    assert_eq!(reboot.subject, PR);
    assert_eq!(reboot.details["head_sha"], SHA);
    assert_eq!(reboot.details["succeeded"], true);
    assert_eq!(reboot.details["argv0"], "/usr/local/bin/reboot-runner");
}

#[tokio::test]
async fn a_reboot_that_cannot_run_asks_the_user_to_reboot_by_hand() {
    let repo = seeded().await;
    let failing: tandem::foundry::orchestrator::integrator::RebootRunner =
        Arc::new(|_| Err(RunError::NotFound));
    let failed = run(CiStatus::Failed, Some(CiFailureKind::RunnerInfra), SHA);
    let got = with_reboot(&repo, failing)
        .watch_ci(PR, &failed, None)
        .await
        .unwrap();
    assert!(matches!(got, CiDecision::Paused { .. }));
    let reboot = audits(&repo)
        .await
        .into_iter()
        .find(|a| a.action == "integrator.runner_reboot")
        .unwrap();
    assert_eq!(reboot.details["succeeded"], false);
}

#[test]
fn runner_reboot_cmd_rejects_shell_wrappers() {
    for argv in [
        vec![],
        vec!["".to_string()],
        vec!["sh".to_string(), "-c".into(), "reboot".into()],
        vec!["/bin/bash".to_string(), "-lc".into(), "reboot".into()],
        vec!["zsh".to_string()],
        vec!["cmd.exe".to_string(), "/c".into(), "shutdown".into()],
        vec!["powershell".to_string()],
        vec!["env".to_string(), "sh".into()],
        vec!["reboot-runner".to_string(), "a\nb".into()],
        vec!["reboot-runner".to_string(), "a\0b".into()],
    ] {
        assert!(validate_reboot_cmd(&argv).is_err(), "{argv:?}");
        assert!(
            IntegratorConfig::new(Some(argv.clone())).is_err(),
            "{argv:?}"
        );
    }
    assert!(
        validate_reboot_cmd(&["ssh".into(), "ci-1".into(), "sudo".into(), "reboot".into()]).is_ok()
    );
    assert!(IntegratorConfig::new(None).is_ok());
}

#[tokio::test]
async fn runner_job_over_1h_rejected_for_splitting() {
    assert!(check_job_duration(JOB_CAP).is_ok());
    assert!(check_job_duration(JOB_CAP + Duration::from_secs(1)).is_err());

    let repo = seeded().await;
    let integrator = integrator(&repo);
    let slow = run(CiStatus::Failed, Some(CiFailureKind::RunnerInfra), SHA);
    let long = Some(JOB_CAP + Duration::from_secs(60));
    assert_eq!(
        integrator.watch_ci(PR, &slow, long).await.unwrap(),
        CiDecision::SplitJob
    );
    assert_eq!(
        integrator.watch_ci(PR, &slow, long).await.unwrap(),
        CiDecision::Wait,
        "flagged once per head"
    );
    assert!(questions(&repo).await.is_empty());
    assert!(
        audits(&repo)
            .await
            .iter()
            .any(|a| a.action == "integrator.job_over_cap")
    );
}

#[test]
fn artifacts_before_the_current_success_or_a_week_old_are_pruned() {
    use tandem::foundry::orchestrator::integrator::CiArtifact;
    let day = 86_400.0;
    let now = 100.0 * day;
    let success_at = now - 2.0 * day;
    let artifacts = vec![
        CiArtifact {
            id: "older".into(),
            created_at: success_at - day,
        },
        CiArtifact {
            id: "current".into(),
            created_at: success_at,
        },
        CiArtifact {
            id: "newer".into(),
            created_at: success_at + day,
        },
        CiArtifact {
            id: "ancient-newer".into(),
            created_at: now - 8.0 * day,
        },
    ];
    assert_eq!(
        prunable_artifacts(&artifacts, Some(success_at), now),
        vec!["older".to_string(), "ancient-newer".to_string()]
    );
    assert_eq!(
        prunable_artifacts(&artifacts, None, now),
        vec!["ancient-newer".to_string()],
        "with no success yet only the age ceiling applies"
    );
}

#[tokio::test]
async fn delivery_messages_wake_the_integrator_and_are_acknowledged() {
    let repo = seeded().await;
    let clock = std::sync::atomic::AtomicU32::new(0);
    let send = |kind: MessageKind, to: u32| AgentMessageRecord {
        id: String::new(),
        from_slot: None,
        to_slot: to,
        sprint: Some("s-001".into()),
        task: None,
        kind,
        payload: json!({}),
        status: MessageStatus::Unread,
        created_at: f64::from(clock.fetch_add(1, std::sync::atomic::Ordering::SeqCst)),
    };
    repo.send_message(send(MessageKind::Delivery, 4))
        .await
        .unwrap();
    repo.send_message(send(MessageKind::PrReady, 4))
        .await
        .unwrap();
    repo.send_message(send(MessageKind::Summon, 4))
        .await
        .unwrap();
    repo.send_message(send(MessageKind::StatusNote, 4))
        .await
        .unwrap();
    repo.send_message(send(MessageKind::Delivery, 5))
        .await
        .unwrap();

    let work = integrator(&repo).drain_work(4).await.unwrap();
    let kinds: Vec<MessageKind> = work.iter().map(|w: &Work| w.kind).collect();
    assert_eq!(
        kinds,
        vec![
            MessageKind::Delivery,
            MessageKind::PrReady,
            MessageKind::Summon
        ]
    );
    assert!(integrator(&repo).drain_work(4).await.unwrap().is_empty());
    assert_eq!(repo.unread_messages(5).await.unwrap().len(), 1);
    assert_eq!(
        repo.unread_messages(4).await.unwrap().len(),
        1,
        "other kinds stay unread"
    );
}
