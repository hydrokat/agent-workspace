use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use super::model::{
    ChecksSummary, CiFailureKind, CiRunItem, CiStatus, PrItem, PrState, VcsProvider,
};
use super::remote::{Remote, is_run_url, is_safe_branch, is_valid_host};
pub use super::runner::{CliRun, CliRunner, MAX_OUTPUT_BYTES, RunError, command_runner};

pub type GhRun = CliRun;
pub type GhRunner = CliRunner;

pub const GH_TIMEOUT: Duration = super::runner::CLI_TIMEOUT;
pub const PR_LIMIT: &str = "50";
const JSON_FIELDS: &str = "number,title,author,state,isDraft,url,createdAt,closedAt,mergedAt,statusCheckRollup,headRefOid,headRefName,isCrossRepository";

pub fn default_runner() -> GhRunner {
    command_runner(PathBuf::from("gh"), GH_TIMEOUT, MAX_OUTPUT_BYTES)
}

pub fn list_args(state: &str) -> Vec<String> {
    [
        "pr",
        "list",
        "--state",
        state,
        "--limit",
        PR_LIMIT,
        "--json",
        JSON_FIELDS,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

pub fn failure_reason(error: RunError) -> &'static str {
    match error {
        RunError::NotFound => "gh_missing",
        RunError::Timeout => "timeout",
        RunError::TooLarge => "invalid_output",
        RunError::Io => "gh_failed",
    }
}

pub fn exit_reason(stderr: &str) -> &'static str {
    let lower = stderr.to_lowercase();
    if lower.contains("gh auth login")
        || lower.contains("not logged in")
        || lower.contains("authentication")
        || lower.contains("auth token")
    {
        "gh_not_authenticated"
    } else if lower.contains("no git remotes")
        || lower.contains("none of the git remotes")
        || lower.contains("could not resolve to a repository")
        || lower.contains("not a github repository")
    {
        "no_github_remote"
    } else {
        "gh_failed"
    }
}

#[derive(Debug, Deserialize)]
struct GhAuthor {
    login: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPr {
    number: u64,
    title: String,
    author: Option<GhAuthor>,
    state: String,
    #[serde(default)]
    is_draft: bool,
    url: String,
    created_at: String,
    closed_at: Option<String>,
    merged_at: Option<String>,
    #[serde(default)]
    head_ref_oid: Option<String>,
    #[serde(default)]
    head_ref_name: Option<String>,
    #[serde(default)]
    is_cross_repository: bool,
    #[serde(default)]
    status_check_rollup: Option<Vec<serde_json::Value>>,
}

pub fn reduce_checks(rollup: &[serde_json::Value]) -> ChecksSummary {
    let mut summary = ChecksSummary {
        total: rollup.len() as u32,
        ..ChecksSummary::default()
    };
    for entry in rollup {
        let text = |key: &str| {
            entry
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_uppercase()
        };
        let outcome = if entry.get("state").is_some() && entry.get("conclusion").is_none() {
            match text("state").as_str() {
                "SUCCESS" => Outcome::Passed,
                "FAILURE" | "ERROR" => Outcome::Failing,
                _ => Outcome::Pending,
            }
        } else if text("status") != "COMPLETED" {
            Outcome::Pending
        } else {
            match text("conclusion").as_str() {
                "SUCCESS" | "NEUTRAL" | "SKIPPED" => Outcome::Passed,
                "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED"
                | "STARTUP_FAILURE" => Outcome::Failing,
                _ => Outcome::Pending,
            }
        };
        match outcome {
            Outcome::Passed => summary.passed += 1,
            Outcome::Failing => summary.failing += 1,
            Outcome::Pending => summary.pending += 1,
        }
    }
    summary
}

enum Outcome {
    Passed,
    Failing,
    Pending,
}

pub fn is_pull_request_url_shape(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let mut parts = rest.split('/');
    let host = parts.next().unwrap_or("");
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    let kind = parts.next().unwrap_or("");
    let number = parts.next().unwrap_or("");
    let tail = parts.next();
    is_valid_host(host)
        && !owner.is_empty()
        && !repo.is_empty()
        && kind == "pull"
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
        && tail.is_none_or(|t| t.is_empty())
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn is_safe_pr_url(url: &str, allowed_hosts: &[String]) -> bool {
    if !is_pull_request_url_shape(url) {
        return false;
    }
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("");
    host.eq_ignore_ascii_case("github.com")
        || allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
}

pub fn is_commit_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.chars().all(|c| c.is_ascii_hexdigit())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidOutput;

pub fn parse_prs(stdout: &str, allowed_hosts: &[String]) -> Result<Vec<PrItem>, InvalidOutput> {
    let raw: Vec<GhPr> = serde_json::from_str(stdout).map_err(|_| InvalidOutput)?;
    Ok(raw
        .into_iter()
        .filter(|pr| is_safe_pr_url(&pr.url, allowed_hosts))
        .map(|pr| {
            let state = match pr.state.to_uppercase().as_str() {
                "MERGED" => PrState::Merged,
                "CLOSED" => PrState::Closed,
                _ => PrState::Open,
            };
            let state = if pr.merged_at.is_some() {
                PrState::Merged
            } else {
                state
            };
            PrItem {
                provider: VcsProvider::GitHub,
                head_sha: pr.head_ref_oid.filter(|sha| is_commit_sha(sha)),
                // A fork chooses its own branch names, so they never match a task.
                head_branch: pr
                    .head_ref_name
                    .filter(|b| !pr.is_cross_repository && is_safe_branch(b)),
                number: pr.number,
                title: pr.title,
                author: pr.author.and_then(|a| a.login).unwrap_or_default(),
                state,
                is_draft: pr.is_draft,
                url: pr.url,
                created_at: pr.created_at,
                closed_at: pr.closed_at,
                merged_at: pr.merged_at,
                checks: pr
                    .status_check_rollup
                    .as_deref()
                    .map(reduce_checks)
                    .unwrap_or_default(),
            }
        })
        .collect())
}

const RUN_LIMIT: &str = "20";
const RUN_FIELDS: &str = "databaseId,status,conclusion,url,headSha,headBranch";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhRunRow {
    database_id: u64,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    head_branch: String,
}

fn run_status(status: &str, conclusion: &str) -> CiStatus {
    if status != "completed" {
        return match status {
            "in_progress" => CiStatus::Running,
            _ => CiStatus::Pending,
        };
    }
    match conclusion {
        "success" | "neutral" => CiStatus::Passed,
        "failure" | "timed_out" | "startup_failure" | "action_required" => CiStatus::Failed,
        _ => CiStatus::Canceled,
    }
}

pub fn failure_kind(conclusion: &str) -> CiFailureKind {
    match conclusion {
        "failure" => CiFailureKind::CodeDefect,
        "startup_failure" | "timed_out" | "action_required" => CiFailureKind::RunnerInfra,
        _ => CiFailureKind::Unknown,
    }
}

pub fn list_ci_runs(
    repo: &Path,
    remote: &Remote,
    branch: Option<&str>,
    runner: &CliRunner,
) -> Result<Vec<CiRunItem>, &'static str> {
    if branch.is_some_and(|b| !is_safe_branch(b)) {
        return Err("invalid_input");
    }
    let mut args = vec!["run", "list"];
    if let Some(branch) = branch {
        args.extend(["--branch", branch]);
    }
    args.extend(["--limit", RUN_LIMIT, "--json", RUN_FIELDS]);
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let run = runner(repo, &args).map_err(failure_reason)?;
    if run.code != 0 {
        return Err(exit_reason(&run.stderr));
    }
    let rows: Vec<GhRunRow> = serde_json::from_str(&run.stdout).map_err(|_| "invalid_output")?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let conclusion = row.conclusion.filter(|c| !c.is_empty());
            let status = run_status(&row.status, conclusion.as_deref().unwrap_or(""));
            CiRunItem {
                provider: VcsProvider::GitHub,
                external_run_id: row.database_id.to_string(),
                branch: crate::sanitize::clean(&row.head_branch),
                head_sha: row.head_sha.filter(|sha| is_commit_sha(sha)),
                failure: (status == CiStatus::Failed)
                    .then(|| failure_kind(conclusion.as_deref().unwrap_or(""))),
                conclusion: conclusion.map(|c| crate::sanitize::clean(&c)),
                status,
                url: if is_run_url(remote, &row.url) {
                    row.url
                } else {
                    String::new()
                },
            }
        })
        .collect())
}
