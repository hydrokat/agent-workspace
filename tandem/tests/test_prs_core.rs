mod common;

use common::TempDir;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tandem::prs::{
    self, EMPTY_MESSAGE, GhRun, GhRunner, PrState, RepoStatus, RunError, StateFilter,
    command_runner,
};

const OPEN: &str = include_str!("fixtures/prs/gh-open.json");
const CLOSED: &str = include_str!("fixtures/prs/gh-closed.json");
const MERGED: &str = include_str!("fixtures/prs/gh-merged.json");
const HOSTILE: &str = include_str!("fixtures/prs/gh-hostile.json");
const MALFORMED: &str = include_str!("fixtures/prs/gh-malformed.json");

fn git_repo(path: &Path) {
    std::fs::create_dir_all(path.join(".git")).unwrap();
}

fn workspace_with(codebases: &[&str], non_git: &[&str]) -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let ws = tmp.path().join("ws");
    git_repo(&ws);
    std::fs::create_dir_all(ws.join("codebase-symlinks")).unwrap();
    for name in codebases {
        let target = tmp.path().join(name);
        git_repo(&target);
        std::os::unix::fs::symlink(&target, ws.join("codebase-symlinks").join(name)).unwrap();
    }
    for name in non_git {
        let target = tmp.path().join(name);
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, ws.join("codebase-symlinks").join(name)).unwrap();
    }
    (tmp, ws)
}

fn ok(stdout: &str) -> Result<GhRun, RunError> {
    Ok(GhRun {
        code: 0,
        stdout: stdout.to_string(),
        stderr: String::new(),
    })
}

fn fixed_runner(open: &'static str, closed: &'static str, merged: &'static str) -> GhRunner {
    Arc::new(move |_cwd, args| {
        let state = args
            .iter()
            .position(|a| a == "--state")
            .map(|i| args[i + 1].as_str())
            .unwrap_or("");
        match state {
            "open" => ok(open),
            "closed" => ok(closed),
            "merged" => ok(merged),
            other => panic!("unexpected state {other}"),
        }
    })
}

fn repo_names(result: &prs::PrListResult) -> Vec<String> {
    result.repos.iter().map(|r| r.name.clone()).collect()
}

#[test]
fn parses_open_prs_with_check_summaries() {
    let (_t, ws) = workspace_with(&[], &[]);
    let runner = fixed_runner(OPEN, "[]", "[]");
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();

    assert_eq!(result.schema, 1);
    assert_eq!(result.empty_message, EMPTY_MESSAGE);
    let repo = &result.repos[0];
    assert_eq!(repo.status, RepoStatus::Ok);
    assert_eq!(repo.prs.len(), 3);

    let failing = &repo.prs[0];
    assert_eq!(failing.number, 27);
    assert_eq!(failing.author, "hydrokat");
    assert_eq!(failing.state, PrState::Open);
    assert!(!failing.is_draft);
    assert_eq!(
        (
            failing.checks.passed,
            failing.checks.total,
            failing.checks.failing,
            failing.checks.pending
        ),
        (0, 3, 3, 0)
    );

    let draft = &repo.prs[1];
    assert!(draft.is_draft);
    assert_eq!(
        (
            draft.checks.passed,
            draft.checks.total,
            draft.checks.failing,
            draft.checks.pending
        ),
        (1, 3, 0, 2)
    );

    let green = &repo.prs[2];
    assert_eq!(
        (
            green.checks.passed,
            green.checks.total,
            green.checks.failing,
            green.checks.pending
        ),
        (3, 3, 0, 0)
    );
}

#[test]
fn closed_filter_merges_closed_and_merged_newest_first() {
    let (_t, ws) = workspace_with(&[], &[]);
    let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let runner: GhRunner = Arc::new(move |cwd, args| {
        log.lock().unwrap().push(args.to_vec());
        assert!(cwd.join(".git").exists());
        let state = &args[args.iter().position(|a| a == "--state").unwrap() + 1];
        if state == "closed" {
            ok(CLOSED)
        } else {
            ok(MERGED)
        }
    });
    let result = prs::list(&ws, StateFilter::Closed, None, &runner).unwrap();
    let repo = &result.repos[0];
    assert_eq!(
        repo.prs.iter().map(|p| p.number).collect::<Vec<_>>(),
        vec![20, 21]
    );
    assert_eq!(repo.prs[0].state, PrState::Merged);
    assert_eq!(repo.prs[1].state, PrState::Closed);

    let calls = seen.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for args in calls.iter() {
        assert_eq!(&args[..2], ["pr", "list"]);
        assert!(args.contains(&"--limit".to_string()));
        assert!(args.contains(&"50".to_string()));
        assert!(args.contains(&"--json".to_string()));
    }
}

#[test]
fn discovery_includes_workspace_git_codebases_and_skips_non_git() {
    let (_t, ws) = workspace_with(&["alpha", "beta"], &["docs-only"]);
    let runner = fixed_runner("[]", "[]", "[]");
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    assert_eq!(repo_names(&result), vec!["ws", "alpha", "beta"]);
}

#[test]
fn discovery_deduplicates_symlinks_to_the_same_repo() {
    let (t, ws) = workspace_with(&["alpha"], &[]);
    std::os::unix::fs::symlink(
        t.path().join("alpha"),
        ws.join("codebase-symlinks").join("alpha-again"),
    )
    .unwrap();
    let runner = fixed_runner("[]", "[]", "[]");
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    assert_eq!(result.repos.len(), 2);
}

#[test]
fn colliding_display_names_get_unique_suffixes_and_route_to_the_right_repo() {
    let (t, ws) = workspace_with(&[], &[]);
    let same = t.path().join("elsewhere").join("ws");
    git_repo(&same);
    std::os::unix::fs::symlink(&same, ws.join("codebase-symlinks").join("ws")).unwrap();

    let runner: GhRunner = Arc::new(|cwd, _args| {
        let marker = if cwd.ends_with("elsewhere/ws") { 2 } else { 1 };
        ok(&format!(
            r#"[{{"number": {marker}, "title": "t", "author": {{"login": "a"}}, "state": "OPEN", "isDraft": false, "url": "https://github.com/o/r/pull/{marker}", "createdAt": "2026-11-01T00:00:00Z", "closedAt": null, "mergedAt": null, "statusCheckRollup": []}}]"#
        ))
    });
    let all = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    assert_eq!(repo_names(&all), vec!["ws", "ws (2)"]);

    let second = prs::list(&ws, StateFilter::Open, Some("ws (2)"), &runner).unwrap();
    assert_eq!(second.repos.len(), 1);
    assert_eq!(second.repos[0].prs[0].number, 2);
    let first = prs::list(&ws, StateFilter::Open, Some("ws"), &runner).unwrap();
    assert_eq!(first.repos[0].prs[0].number, 1);
}

#[test]
fn repo_filter_selects_one_and_unknown_repo_errors() {
    let (_t, ws) = workspace_with(&["alpha"], &[]);
    let runner = fixed_runner("[]", "[]", "[]");
    let result = prs::list(&ws, StateFilter::Open, Some("alpha"), &runner).unwrap();
    assert_eq!(repo_names(&result), vec!["alpha"]);
    assert!(prs::list(&ws, StateFilter::Open, Some("nope"), &runner).is_err());
}

fn failing_runner(result: fn() -> Result<GhRun, RunError>) -> GhRunner {
    Arc::new(move |_cwd, _args| result())
}

fn unavailable_reason(runner: GhRunner) -> String {
    let (_t, ws) = workspace_with(&[], &[]);
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    let repo = &result.repos[0];
    assert_eq!(repo.status, RepoStatus::Unavailable);
    assert!(repo.prs.is_empty());
    repo.reason.clone().expect("reason")
}

#[test]
fn gh_missing_maps_to_gh_missing() {
    assert_eq!(
        unavailable_reason(failing_runner(|| Err(RunError::NotFound))),
        "gh_missing"
    );
}

#[test]
fn auth_failure_maps_to_gh_not_authenticated() {
    let r = failing_runner(|| {
        Ok(GhRun {
            code: 4,
            stdout: String::new(),
            stderr: "To get started with GitHub CLI, please run:  gh auth login".into(),
        })
    });
    assert_eq!(unavailable_reason(r), "gh_not_authenticated");
}

#[test]
fn missing_remote_maps_to_no_github_remote() {
    let r = failing_runner(|| {
        Ok(GhRun {
            code: 1,
            stdout: String::new(),
            stderr: "no git remotes found".into(),
        })
    });
    assert_eq!(unavailable_reason(r), "no_github_remote");
}

#[test]
fn other_nonzero_exit_maps_to_gh_failed() {
    let r = failing_runner(|| {
        Ok(GhRun {
            code: 1,
            stdout: String::new(),
            stderr: "boom".into(),
        })
    });
    assert_eq!(unavailable_reason(r), "gh_failed");
}

#[test]
fn timeout_and_oversize_and_bad_json_map_to_their_reasons() {
    assert_eq!(
        unavailable_reason(failing_runner(|| Err(RunError::Timeout))),
        "timeout"
    );
    assert_eq!(
        unavailable_reason(failing_runner(|| Err(RunError::TooLarge))),
        "invalid_output"
    );
    assert_eq!(
        unavailable_reason(fixed_runner(MALFORMED, "[]", "[]")),
        "invalid_output"
    );
}

#[test]
fn hostile_urls_are_dropped_and_only_https_github_pull_urls_survive() {
    let (_t, ws) = workspace_with(&[], &[]);
    let runner = fixed_runner(HOSTILE, "[]", "[]");
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    let urls: Vec<&str> = result.repos[0].prs.iter().map(|p| p.url.as_str()).collect();
    assert_eq!(urls, vec!["https://github.com/o/r/pull/5"]);
}

#[test]
fn stderr_secrets_and_paths_never_reach_the_json() {
    let (_t, ws) = workspace_with(&[], &[]);
    let runner: GhRunner = Arc::new(|_cwd, _args| {
        Ok(GhRun {
            code: 1,
            stdout: String::new(),
            stderr: "ghp_SECRET123 failed at /Users/someone/private".into(),
        })
    });
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    let json = serde_json::to_string(&result).unwrap();
    assert!(!json.contains("ghp_SECRET123"));
    assert!(!json.contains("/Users/someone"));
    assert!(!json.contains(ws.to_string_lossy().as_ref()));
}

#[test]
fn json_contract_has_stable_shape() {
    let (_t, ws) = workspace_with(&[], &[]);
    let runner = fixed_runner(OPEN, "[]", "[]");
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["state"], "open");
    assert_eq!(value["empty_message"], EMPTY_MESSAGE);
    let repo = &value["repos"][0];
    assert_eq!(repo["status"], "ok");
    assert!(repo["reason"].is_null());
    let pr = &repo["prs"][0];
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
        assert!(pr.get(key).is_some(), "missing {key}");
    }
    assert_eq!(pr["state"], "open");
    assert_eq!(pr["checks"]["failing"], 3);
}

#[test]
fn empty_message_is_the_required_copy() {
    assert_eq!(
        EMPTY_MESSAGE,
        "Your repository does not have PRs or your CLI is not yet configured."
    );
}

#[test]
fn no_repositories_yields_empty_repo_list() {
    let tmp = TempDir::new();
    let runner = fixed_runner("[]", "[]", "[]");
    let result = prs::list(tmp.path(), StateFilter::Open, None, &runner).unwrap();
    assert!(result.repos.is_empty());
}

#[test]
fn repos_are_fetched_concurrently_but_bounded() {
    let (_t, ws) = workspace_with(&["a", "b", "c", "d", "e", "f"], &[]);
    let active = Arc::new(Mutex::new((0usize, 0usize)));
    let probe = active.clone();
    let runner: GhRunner = Arc::new(move |_cwd, _args| {
        {
            let mut g = probe.lock().unwrap();
            g.0 += 1;
            g.1 = g.1.max(g.0);
        }
        std::thread::sleep(Duration::from_millis(60));
        probe.lock().unwrap().0 -= 1;
        ok("[]")
    });
    prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    let peak = active.lock().unwrap().1;
    assert!(peak >= 2, "expected concurrency, peak {peak}");
    assert!(peak <= 4, "expected bound of 4, peak {peak}");
}

fn write_stub(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("gh-stub");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn command_runner_times_out_a_hung_gh() {
    let tmp = TempDir::new();
    let stub = write_stub(tmp.path(), "sleep 30");
    let runner = command_runner(stub, Duration::from_millis(300), 1024 * 1024);
    let started = Instant::now();
    let out = runner(tmp.path(), &["pr".to_string()]);
    assert!(matches!(out, Err(RunError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn command_runner_rejects_oversized_output() {
    let tmp = TempDir::new();
    let stub = write_stub(tmp.path(), "yes x | head -c 200000");
    let runner = command_runner(stub, Duration::from_secs(5), 1024);
    assert!(matches!(runner(tmp.path(), &[]), Err(RunError::TooLarge)));
}

#[test]
fn command_runner_reports_missing_binary() {
    let tmp = TempDir::new();
    let runner = command_runner(
        tmp.path().join("does-not-exist"),
        Duration::from_secs(1),
        1024,
    );
    assert!(matches!(runner(tmp.path(), &[]), Err(RunError::NotFound)));
}

#[test]
fn command_runner_captures_stdout_exit_code_and_cwd() {
    let tmp = TempDir::new();
    let stub = write_stub(tmp.path(), "echo \"$1|$(basename \"$PWD\")\"; exit 3");
    let runner = command_runner(stub, Duration::from_secs(5), 1024);
    let out = runner(tmp.path(), &["hello".to_string()]).unwrap();
    assert_eq!(out.code, 3);
    assert!(out.stdout.starts_with("hello|"));
}
