#![cfg(unix)]

mod common;

use common::TempDir;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tandem::prs::glab::{self, GlabError};
use tandem::prs::remote::Remote;
use tandem::prs::{
    self, CiFailureKind, CiStatus, CliRun, CliRunner, PrState, RepoStatus, RunError, Runners,
    StateFilter, VcsProvider,
};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn remote() -> Remote {
    Remote {
        provider: VcsProvider::GitLab,
        host: "gitlab.corp.example".to_string(),
    }
}

fn mr(iid: u64, state: &str) -> Value {
    json!({
        "iid": iid,
        "title": format!("MR {iid}"),
        "author": {"username": "dev"},
        "state": state,
        "draft": false,
        "web_url": format!("https://gitlab.corp.example/g/r/-/merge_requests/{iid}"),
        "created_at": "2026-12-01T00:00:00.000Z",
        "closed_at": null,
        "merged_at": null,
        "sha": SHA,
        "source_branch": "feature/x"
    })
}

fn pipeline(id: u64, status: &str) -> Value {
    json!({
        "id": id,
        "status": status,
        "ref": "feature/x",
        "sha": SHA,
        "web_url": format!("https://gitlab.corp.example/g/r/-/pipelines/{id}")
    })
}

fn job(status: &str, reason: Option<&str>, allow_failure: bool) -> Value {
    json!({"status": status, "failure_reason": reason, "allow_failure": allow_failure})
}

type Calls = Arc<Mutex<Vec<Vec<String>>>>;

fn scripted(
    reply: impl Fn(&[String]) -> Result<CliRun, RunError> + Send + Sync + 'static,
) -> (CliRunner, Calls) {
    let calls: Calls = Arc::default();
    let log = calls.clone();
    let runner: CliRunner = Arc::new(move |_cwd, args| {
        log.lock().unwrap().push(args.to_vec());
        reply(args)
    });
    (runner, calls)
}

fn out(body: Value) -> Result<CliRun, RunError> {
    Ok(CliRun {
        code: 0,
        stdout: body.to_string(),
        stderr: String::new(),
    })
}

fn fail(stderr: &str) -> Result<CliRun, RunError> {
    Ok(CliRun {
        code: 1,
        stdout: String::new(),
        stderr: stderr.to_string(),
    })
}

fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn gitlab_workspace() -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "git@gitlab.corp.example:g/r.git"],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    }
    (tmp, ws)
}

fn list(ws: &Path, state: StateFilter, glab: CliRunner) -> prs::RepoPrs {
    let gh: CliRunner = Arc::new(|_, _| panic!("gh must not run for a GitLab origin"));
    prs::list_with(ws, state, None, &Runners { gh, glab })
        .unwrap()
        .repos
        .remove(0)
}

#[test]
fn a_gitlab_origin_is_listed_with_glab_and_pipeline_checks() {
    let (_t, ws) = gitlab_workspace();
    let (runner, calls) = scripted(|args| match args[0].as_str() {
        "mr" => out(json!([mr(4, "opened")])),
        "ci" => out(json!([pipeline(30, "failed"), pipeline(29, "success")])),
        other => panic!("unexpected {other}"),
    });
    let repo = list(&ws, StateFilter::Open, runner);

    assert_eq!(repo.status, RepoStatus::Ok);
    let item = &repo.prs[0];
    assert_eq!(item.number, 4);
    assert_eq!(item.provider, VcsProvider::GitLab);
    assert_eq!(item.state, PrState::Open);
    assert_eq!(item.author, "dev");
    assert_eq!(item.head_sha.as_deref(), Some(SHA));
    assert_eq!((item.checks.total, item.checks.failing), (1, 1));

    let calls = calls.lock().unwrap();
    assert_eq!(&calls[0][..2], ["mr", "list"]);
    assert!(has(&calls[0], "--output") && has(&calls[0], "json"));
    assert!(!has(&calls[0], "--closed") && !has(&calls[0], "--merged"));
}

#[test]
fn closed_merges_closed_and_merged_newest_first() {
    let (_t, ws) = gitlab_workspace();
    let (runner, calls) = scripted(|args| {
        if args[0] == "ci" {
            return out(json!([]));
        }
        let mut item = if has(args, "--merged") {
            let mut m = mr(2, "merged");
            m["merged_at"] = json!("2026-12-05T00:00:00.000Z");
            m
        } else {
            mr(3, "closed")
        };
        if has(args, "--closed") {
            item["closed_at"] = json!("2026-12-03T00:00:00.000Z");
        }
        out(json!([item]))
    });
    let repo = list(&ws, StateFilter::Closed, runner);

    let seen: Vec<(u64, PrState)> = repo.prs.iter().map(|p| (p.number, p.state)).collect();
    assert_eq!(seen, vec![(2, PrState::Merged), (3, PrState::Closed)]);
    let calls = calls.lock().unwrap();
    assert!(calls.iter().any(|c| has(c, "--closed")));
    assert!(calls.iter().any(|c| has(c, "--merged")));
}

#[test]
fn a_failing_pipeline_lookup_does_not_hide_the_merge_requests() {
    let (_t, ws) = gitlab_workspace();
    let (runner, _) = scripted(|args| match args[0].as_str() {
        "mr" => out(json!([mr(4, "opened")])),
        _ => fail("boom"),
    });
    let repo = list(&ws, StateFilter::Open, runner);
    assert_eq!(repo.status, RepoStatus::Ok);
    assert_eq!(repo.prs[0].checks.total, 0);
}

#[test]
fn glab_foreign_web_url_dropped() {
    let (_t, ws) = gitlab_workspace();
    let (runner, _) = scripted(|args| {
        if args[0] == "ci" {
            return out(json!([]));
        }
        let mut evil = mr(5, "opened");
        evil["web_url"] = json!("https://evil.example/g/r/-/merge_requests/5");
        let mut script = mr(6, "opened");
        script["web_url"] = json!("javascript:alert(1)");
        out(json!([evil, script, mr(7, "opened")]))
    });
    let repo = list(&ws, StateFilter::Open, runner);
    assert_eq!(
        repo.prs.iter().map(|p| p.number).collect::<Vec<_>>(),
        vec![7]
    );
}

#[test]
fn glab_control_chars_sanitized() {
    let (_t, ws) = gitlab_workspace();
    let (runner, _) = scripted(|args| {
        if args[0] == "ci" {
            return out(json!([]));
        }
        let mut item = mr(8, "opened");
        item["title"] = json!("evil \u{1b}]52;c;AAAA\u{7} title");
        item["author"] = json!({"username": "mal\u{1b}[31mory"});
        item["sha"] = json!("--exec=x");
        out(json!([item]))
    });
    let repo = list(&ws, StateFilter::Open, runner);
    let item = &repo.prs[0];
    assert!(
        !item.title.chars().any(char::is_control),
        "{:?}",
        item.title
    );
    assert!(!item.author.chars().any(char::is_control));
    assert_eq!(item.head_sha, None);
}

#[test]
fn glab_stderr_tokens_never_exposed() {
    let (_t, ws) = gitlab_workspace();
    let (runner, _) = scripted(|_| {
        fail(
            "401 Unauthorized: token glpat-SECRET123 in /Users/someone/.config; run glab auth login",
        )
    });
    let repo = list(&ws, StateFilter::Open, runner);
    assert_eq!(repo.reason.as_deref(), Some("glab_not_authenticated"));
    let json = serde_json::to_string(&repo).unwrap();
    assert!(!json.contains("glpat-"));
    assert!(!json.contains("/Users/someone"));
}

#[test]
fn glab_failures_map_to_coarse_reasons() {
    type Reply = fn() -> Result<CliRun, RunError>;
    let cases: [(Reply, &str); 6] = [
        (|| Err(RunError::NotFound), "glab_missing"),
        (|| Err(RunError::Timeout), "timeout"),
        (|| Err(RunError::TooLarge), "invalid_output"),
        (|| fail("404 Project Not Found"), "no_gitlab_remote"),
        (|| fail("something else"), "glab_failed"),
        (|| out(json!({"not": "a list"})), "invalid_output"),
    ];
    for (reply, reason) in cases {
        let (_t, ws) = gitlab_workspace();
        let (runner, _) = scripted(move |_| reply());
        let repo = list(&ws, StateFilter::Open, runner);
        assert_eq!(repo.status, RepoStatus::Unavailable, "{reason}");
        assert_eq!(repo.reason.as_deref(), Some(reason));
    }
}

#[test]
fn viewing_a_merge_request_rolls_up_its_head_pipeline_jobs() {
    let (runner, calls) = scripted(|args| match args[0].as_str() {
        "mr" => {
            let mut item = mr(4, "opened");
            item["head_pipeline"] = pipeline(31, "running");
            out(item)
        }
        "api" => out(json!([
            job("success", None, false),
            job("skipped", None, false),
            job("failed", Some("script_failure"), false),
            job("failed", Some("script_failure"), true),
            job("running", None, false),
            job("manual", None, true),
            job("manual", None, false),
            job("canceled", None, false),
        ])),
        other => panic!("unexpected {other}"),
    });
    let item = glab::view_mr(Path::new("."), &remote(), 4, &runner).unwrap();

    assert_eq!(item.head_sha.as_deref(), Some(SHA));
    let checks = item.checks;
    assert_eq!(
        (checks.total, checks.passed, checks.failing, checks.pending),
        (8, 4, 2, 2)
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls[0], ["mr", "view", "4", "--output", "json"]);
    assert_eq!(
        calls[1],
        ["api", "projects/:id/pipelines/31/jobs?per_page=100"]
    );
}

#[test]
fn viewing_reports_no_checks_without_a_pipeline_and_fails_on_a_foreign_url() {
    let (runner, calls) = scripted(|_| out(mr(4, "opened")));
    let item = glab::view_mr(Path::new("."), &remote(), 4, &runner).unwrap();
    assert_eq!(item.checks.total, 0);
    assert_eq!(calls.lock().unwrap().len(), 1);

    let (runner, _) = scripted(|_| {
        let mut item = mr(4, "opened");
        item["web_url"] = json!("https://evil.example/g/r/-/merge_requests/4");
        out(item)
    });
    assert_eq!(
        glab::view_mr(Path::new("."), &remote(), 4, &runner),
        Err(GlabError("invalid_output"))
    );
}

#[test]
fn a_pipeline_whose_jobs_cannot_be_read_is_an_error_not_a_pass() {
    let (runner, _) = scripted(|args| {
        if args[0] == "api" {
            return fail("boom");
        }
        let mut item = mr(4, "opened");
        item["head_pipeline"] = pipeline(31, "success");
        out(item)
    });
    assert_eq!(
        glab::view_mr(Path::new("."), &remote(), 4, &runner),
        Err(GlabError("glab_failed"))
    );
}

#[test]
fn ci_runs_are_normalised_and_failures_classified() {
    let (runner, calls) = scripted(|args| {
        if args[0] == "ci" {
            let mut foreign = pipeline(44, "success");
            foreign["web_url"] = json!("https://evil.example/p");
            return out(json!([
                pipeline(41, "failed"),
                pipeline(42, "failed"),
                pipeline(43, "running"),
                foreign,
                pipeline(45, "skipped"),
                pipeline(46, "manual"),
                pipeline(47, "canceled"),
                pipeline(48, "waiting_for_resource"),
            ]));
        }
        if args[1].contains("/41/") {
            out(json!([
                job("failed", Some("runner_system_failure"), false),
                job("failed", Some("stuck_or_timeout_failure"), false)
            ]))
        } else {
            out(json!([
                job("failed", Some("runner_system_failure"), false),
                job("failed", Some("script_failure"), false)
            ]))
        }
    });
    let runs = glab::list_ci_runs(Path::new("."), &remote(), Some("feature/x"), &runner).unwrap();

    let statuses: Vec<CiStatus> = runs.iter().map(|r| r.status).collect();
    assert_eq!(
        statuses,
        vec![
            CiStatus::Failed,
            CiStatus::Failed,
            CiStatus::Running,
            CiStatus::Passed,
            CiStatus::Canceled,
            CiStatus::Manual,
            CiStatus::Canceled,
            CiStatus::Pending,
        ]
    );
    assert_eq!(runs[0].failure, Some(CiFailureKind::RunnerInfra));
    assert_eq!(runs[0].conclusion.as_deref(), Some("runner_system_failure"));
    assert_eq!(runs[1].failure, Some(CiFailureKind::CodeDefect));
    assert_eq!(runs[1].conclusion.as_deref(), Some("script_failure"));
    assert_eq!(runs[2].failure, None);
    assert_eq!(runs[3].url, "", "a foreign run URL is dropped");
    assert_eq!(runs[0].external_run_id, "41");
    assert_eq!(runs[0].head_sha.as_deref(), Some(SHA));
    assert!(
        calls.lock().unwrap()[0]
            .windows(2)
            .any(|w| w == ["--ref", "feature/x"])
    );
}

#[test]
fn every_named_failure_reason_has_a_class() {
    for (reason, kind) in [
        ("runner_system_failure", CiFailureKind::RunnerInfra),
        ("stuck_or_timeout_failure", CiFailureKind::RunnerInfra),
        ("runner_unsupported", CiFailureKind::RunnerInfra),
        ("scheduler_failure", CiFailureKind::RunnerInfra),
        ("script_failure", CiFailureKind::CodeDefect),
        ("ci_quota_exceeded", CiFailureKind::AuthOrQuota),
        ("something_new", CiFailureKind::Unknown),
    ] {
        assert_eq!(glab::failure_kind(reason), kind, "{reason}");
    }
}

#[test]
fn branch_names_that_look_like_flags_never_reach_glab() {
    for branch in ["--repo=evil/x", "-R", "a b", "a\nb", ""] {
        let (runner, calls) = scripted(|_| out(json!([])));
        assert_eq!(
            glab::list_ci_runs(Path::new("."), &remote(), Some(branch), &runner),
            Err(GlabError("invalid_input")),
            "{branch:?}"
        );
        assert!(calls.lock().unwrap().is_empty());
    }
}

#[test]
fn a_merge_request_from_a_fork_carries_no_head_branch() {
    let (_tmp, ws) = gitlab_workspace();
    let mut fork = mr(1, "opened");
    fork["source_project_id"] = json!(99);
    fork["target_project_id"] = json!(5);
    let mut own = mr(2, "opened");
    own["source_project_id"] = json!(5);
    own["target_project_id"] = json!(5);
    let body = json!([fork, own]);
    let runner: CliRunner = Arc::new(move |_, args| {
        out(if args[0] == "mr" {
            body.clone()
        } else {
            json!([])
        })
    });

    let prs = list(&ws, StateFilter::Open, runner).prs;

    assert_eq!(prs.len(), 2);
    let branch_of = |n: u64| {
        prs.iter()
            .find(|p| p.number == n)
            .unwrap()
            .head_branch
            .clone()
    };
    assert_eq!(branch_of(1), None);
    assert!(branch_of(2).is_some());
}
