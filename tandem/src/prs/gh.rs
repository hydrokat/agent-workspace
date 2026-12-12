use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use super::model::{ChecksSummary, PrItem, PrState, VcsProvider};
use super::remote::is_valid_host;
pub use super::runner::{CliRun, CliRunner, MAX_OUTPUT_BYTES, RunError, command_runner};

pub type GhRun = CliRun;
pub type GhRunner = CliRunner;

pub const GH_TIMEOUT: Duration = super::runner::CLI_TIMEOUT;
pub const PR_LIMIT: &str = "50";
const JSON_FIELDS: &str = "number,title,author,state,isDraft,url,createdAt,closedAt,mergedAt,statusCheckRollup,headRefOid";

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
