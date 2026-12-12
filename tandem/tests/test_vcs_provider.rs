#![cfg(unix)]

mod common;

use common::TempDir;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tandem::prs::remote::{self, Remote};
use tandem::prs::{
    self, CiFailureKind, CiRunItem, CiStatus, CliRunner, GhRunner, PrItem, RunError, StateFilter,
    VcsProvider, command_runner,
};
use tandem::ui::link::{LinkError, UrlSpawner, open_pr_url};

fn parsed(url: &str) -> Option<(VcsProvider, String)> {
    remote::parse_remote_url(url, &[]).map(|r: Remote| (r.provider, r.host))
}

#[test]
fn origin_urls_resolve_to_provider_and_web_host() {
    let gh = VcsProvider::GitHub;
    let gl = VcsProvider::GitLab;
    for (url, provider, host) in [
        ("git@github.com:o/r.git", gh, "github.com"),
        ("https://github.com/o/r", gh, "github.com"),
        ("ssh://git@github.com:22/o/r.git", gh, "github.com"),
        (
            "https://token@ghe.corp.example/o/r.git",
            gh,
            "ghe.corp.example",
        ),
        ("git@gitlab.com:group/sub/r.git", gl, "gitlab.com"),
        ("https://GitLab.com/group/r.git", gl, "gitlab.com"),
        (
            "deploy@gitlab.corp.example:group/r.git",
            gl,
            "gitlab.corp.example",
        ),
        (
            "https://gitlab.corp.example:8443/group/r.git",
            gl,
            "gitlab.corp.example:8443",
        ),
        ("https://gitlab.com:443/group/r.git", gl, "gitlab.com"),
        (
            "ssh://git@code-gitlab.example:2222/group/r.git",
            gl,
            "code-gitlab.example",
        ),
    ] {
        assert_eq!(parsed(url), Some((provider, host.to_string())), "{url}");
    }
}

#[test]
fn a_configured_host_is_treated_as_gitlab() {
    let hosts = vec!["code.corp.example".to_string()];
    let remote = remote::parse_remote_url("git@code.corp.example:g/r.git", &hosts).unwrap();
    assert_eq!(remote.provider, VcsProvider::GitLab);
    assert_eq!(
        remote::parse_remote_url("git@code.corp.example:g/r.git", &[])
            .unwrap()
            .provider,
        VcsProvider::GitHub
    );
}

#[test]
fn unusable_origins_resolve_to_nothing() {
    for url in [
        "",
        "/srv/repos/r.git",
        "../r",
        "file:///srv/r.git",
        "git@:o/r",
        "https:///o/r",
        "https://bad host/o/r",
        "git@-oProxyCommand=x:o/r",
    ] {
        assert_eq!(parsed(url), None, "{url:?}");
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap()
        .status;
    assert!(status.success(), "git {args:?}");
}

fn repo_with_origin(url: Option<&str>) -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q"]);
    if let Some(url) = url {
        git(&ws, &["remote", "add", "origin", url]);
    }
    (tmp, ws)
}

#[test]
fn the_origin_of_a_real_repository_is_detected() {
    let (_t, ws) = repo_with_origin(Some("git@gitlab.com:group/r.git"));
    let found = remote::origin(&ws).unwrap();
    assert_eq!(found.provider, VcsProvider::GitLab);
    assert_eq!(found.host, "gitlab.com");

    let (_t2, bare) = repo_with_origin(None);
    assert_eq!(remote::origin(&bare), None);
}

#[test]
fn foreign_and_javascript_urls_dropped() {
    let gitlab = Remote {
        provider: VcsProvider::GitLab,
        host: "gitlab.corp.example".to_string(),
    };
    for ok in [
        "https://gitlab.corp.example/group/r/-/merge_requests/7",
        "https://gitlab.corp.example/group/sub/deeper/r.x/-/merge_requests/12/",
    ] {
        assert!(remote::is_safe_change_url(&gitlab, ok), "{ok}");
    }
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "http://gitlab.corp.example/g/r/-/merge_requests/1",
        "https://evil.example/g/r/-/merge_requests/1",
        "https://gitlab.com/g/r/-/merge_requests/1",
        "https://gitlab.corp.example.evil.example/g/r/-/merge_requests/1",
        "https://user@gitlab.corp.example/g/r/-/merge_requests/1",
        "https://gitlab.corp.example/r/-/merge_requests/1",
        "https://gitlab.corp.example/g/../r/-/merge_requests/1",
        "https://gitlab.corp.example/g//r/-/merge_requests/1",
        "https://gitlab.corp.example/g/r/-/merge_requests/1?x=1",
        "https://gitlab.corp.example/g/r/-/merge_requests/1#frag",
        "https://gitlab.corp.example/g/r/-/merge_requests/abc",
        "https://gitlab.corp.example/g/r/-/merge_requests/1/diffs",
        "https://gitlab.corp.example/g/r/merge_requests/1",
        "https://gitlab.corp.example/g/r/pull/1",
        "https://gitlab.corp.example/g/r/-/merge_requests/1 ; rm -rf /",
    ] {
        assert!(!remote::is_safe_change_url(&gitlab, bad), "{bad}");
    }

    let github = Remote {
        provider: VcsProvider::GitHub,
        host: "ghe.corp.example".to_string(),
    };
    assert!(remote::is_safe_change_url(
        &github,
        "https://ghe.corp.example/o/r/pull/3"
    ));
    assert!(!remote::is_safe_change_url(
        &github,
        "https://evil.example/o/r/pull/3"
    ));
    assert!(!remote::is_safe_change_url(
        &github,
        "https://ghe.corp.example/g/r/-/merge_requests/3"
    ));
}

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl UrlSpawner for Recorder {
    fn spawn(&self, _program: &str, args: &[&str]) -> io::Result<()> {
        self.0.lock().unwrap().push(args.join(" "));
        Ok(())
    }
}

#[test]
fn the_link_opener_accepts_merge_request_urls_only_in_their_exact_shape() {
    let spawner = Recorder::default();
    let url = "https://gitlab.com/g/sub/r/-/merge_requests/4";
    assert!(open_pr_url(url, "linux", &spawner).is_ok());
    for bad in [
        "https://gitlab.com/g/r/-/issues/4",
        "https://gitlab.com/-/merge_requests/4",
        "https://evil@gitlab.com/g/r/-/merge_requests/4",
        "https://evil@github.com/o/r/pull/4",
    ] {
        assert!(
            matches!(
                open_pr_url(bad, "linux", &spawner),
                Err(LinkError::DisallowedUrl(_))
            ),
            "{bad}"
        );
    }
    assert_eq!(*spawner.0.lock().unwrap(), vec![url.to_string()]);
}

fn write_stub(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("cli-stub");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid.trim()])
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
fn cli_timeout_and_oversize_killed() {
    let tmp = TempDir::new();
    let pid_file = tmp.path().join("pid");

    let hung = write_stub(
        tmp.path(),
        &format!("echo $$ > '{}'\nexec sleep 30", pid_file.display()),
    );
    let runner: CliRunner = command_runner(hung, Duration::from_millis(500), 1024);
    assert!(matches!(runner(tmp.path(), &[]), Err(RunError::Timeout)));
    assert!(!alive(&std::fs::read_to_string(&pid_file).unwrap()));

    let noisy = write_stub(
        tmp.path(),
        &format!("echo $$ > '{}'\nexec yes", pid_file.display()),
    );
    let runner = command_runner(noisy, Duration::from_secs(5), 1024);
    assert!(matches!(runner(tmp.path(), &[]), Err(RunError::TooLarge)));
    assert!(!alive(&std::fs::read_to_string(&pid_file).unwrap()));
}

#[test]
fn a_background_child_holding_the_pipe_cannot_outlast_the_timeout() {
    let tmp = TempDir::new();
    let stub = write_stub(tmp.path(), "sleep 20 &\necho done");
    let runner = command_runner(stub, Duration::from_millis(500), 1024);
    let started = Instant::now();
    assert!(matches!(runner(tmp.path(), &[]), Err(RunError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn run_errors_name_no_tool_and_carry_no_output() {
    for error in [
        RunError::NotFound,
        RunError::Timeout,
        RunError::TooLarge,
        RunError::Io,
    ] {
        assert!(!error.to_string().contains("gh"), "{error}");
    }
}

#[test]
fn github_items_carry_provider_and_head_sha() {
    let (_t, ws) = repo_with_origin(Some("https://github.com/o/r.git"));
    let sha = "a".repeat(40);
    let body = format!(
        r#"[{{"number":1,"title":"t","author":{{"login":"a"}},"state":"OPEN","url":"https://github.com/o/r/pull/1","createdAt":"2026-12-01T00:00:00Z","headRefOid":"{sha}"}},
            {{"number":2,"title":"t","author":{{"login":"a"}},"state":"OPEN","url":"https://github.com/o/r/pull/2","createdAt":"2026-12-01T00:00:00Z","headRefOid":"--exec=x"}}]"#
    );
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = asked.clone();
    let runner: GhRunner = Arc::new(move |_cwd, args| {
        log.lock().unwrap().push(args.join(" "));
        Ok(prs::GhRun {
            code: 0,
            stdout: body.clone(),
            stderr: String::new(),
        })
    });
    let result = prs::list(&ws, StateFilter::Open, None, &runner).unwrap();
    let items = &result.repos[0].prs;
    assert_eq!(items[0].provider, VcsProvider::GitHub);
    assert_eq!(items[0].head_sha.as_deref(), Some(sha.as_str()));
    assert_eq!(items[1].head_sha, None);
    assert!(asked.lock().unwrap()[0].contains("headRefOid"));
}

#[test]
fn the_new_json_fields_are_additive() {
    let old = r#"{"number":1,"title":"t","author":"a","state":"open","is_draft":false,"url":"u","created_at":"c","closed_at":null,"merged_at":null,"checks":{"passed":0,"total":0,"failing":0,"pending":0}}"#;
    let item: PrItem = serde_json::from_str(old).unwrap();
    assert_eq!(item.provider, VcsProvider::GitHub);
    assert_eq!(item.head_sha, None);

    let value = serde_json::to_value(&item).unwrap();
    assert_eq!(value["provider"], "github");
    assert_eq!(serde_json::to_value(VcsProvider::GitLab).unwrap(), "gitlab");

    let run = CiRunItem {
        provider: VcsProvider::GitLab,
        external_run_id: "9".to_string(),
        branch: "b".to_string(),
        head_sha: None,
        status: CiStatus::Failed,
        conclusion: Some("script_failure".to_string()),
        failure: Some(CiFailureKind::CodeDefect),
        url: "u".to_string(),
    };
    let value = serde_json::to_value(&run).unwrap();
    assert_eq!(value["status"], "failed");
    assert_eq!(value["failure"], "code_defect");
}

#[test]
fn a_pull_request_from_a_fork_carries_no_head_branch() {
    let rows = r#"[
        {"number":1,"title":"t","state":"OPEN","url":"https://github.com/o/r/pull/1","createdAt":"2026-12-01T00:00:00Z","headRefName":"foundry/sprint-s-001","isCrossRepository":true},
        {"number":2,"title":"t","state":"OPEN","url":"https://github.com/o/r/pull/2","createdAt":"2026-12-01T00:00:00Z","headRefName":"foundry/sprint-s-001","isCrossRepository":false}
    ]"#;

    let prs = tandem::prs::gh::parse_prs(rows, &[]).unwrap();

    assert_eq!(prs[0].head_branch, None);
    assert_eq!(prs[1].head_branch.as_deref(), Some("foundry/sprint-s-001"));
}
