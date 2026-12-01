use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::model::{ChecksSummary, PrItem, PrState};

pub const GH_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
pub const PR_LIMIT: &str = "50";
const JSON_FIELDS: &str =
    "number,title,author,state,isDraft,url,createdAt,closedAt,mergedAt,statusCheckRollup";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhRun {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("gh not found")]
    NotFound,
    #[error("gh timed out")]
    Timeout,
    #[error("gh output too large")]
    TooLarge,
    #[error("gh could not be run")]
    Io,
}

pub type GhRunner = Arc<dyn Fn(&Path, &[String]) -> Result<GhRun, RunError> + Send + Sync>;

pub fn default_runner() -> GhRunner {
    command_runner(PathBuf::from("gh"), GH_TIMEOUT, MAX_OUTPUT_BYTES)
}

pub fn command_runner(bin: PathBuf, timeout: Duration, max_bytes: usize) -> GhRunner {
    Arc::new(move |cwd, args| run_command(&bin, cwd, args, timeout, max_bytes))
}

fn read_capped<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
    overflow: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() + n > cap {
                        buf.extend_from_slice(&chunk[..cap.saturating_sub(buf.len())]);
                        overflow.store(true, Ordering::SeqCst);
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
        }
        buf
    })
}

fn run_command(
    bin: &Path,
    cwd: &Path,
    args: &[String],
    timeout: Duration,
    max_bytes: usize,
) -> Result<GhRun, RunError> {
    let mut child = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => RunError::NotFound,
            _ => RunError::Io,
        })?;

    let stdout = child.stdout.take().ok_or(RunError::Io)?;
    let stderr = child.stderr.take().ok_or(RunError::Io)?;
    let out_overflow = Arc::new(AtomicBool::new(false));
    let err_overflow = Arc::new(AtomicBool::new(false));
    let out_reader = read_capped(stdout, max_bytes, out_overflow.clone());
    let err_reader = read_capped(stderr, 64 * 1024, err_overflow);

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if out_overflow.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::TooLarge);
                }
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(RunError::Io),
        }
    };

    let out_bytes = out_reader.join().map_err(|_| RunError::Io)?;
    let err_bytes = err_reader.join().map_err(|_| RunError::Io)?;
    if out_overflow.load(Ordering::SeqCst) {
        return Err(RunError::TooLarge);
    }
    Ok(GhRun {
        code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
    })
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
    !host.is_empty()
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
    host == "github.com" || allowed_hosts.iter().any(|h| h == host)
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

pub fn origin_host(repo: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://"))
        .or_else(|| url.strip_prefix("git@"))?;
    let rest = rest.rsplit('@').next().unwrap_or(rest);
    let host = rest.split(['/', ':']).next()?;
    (!host.is_empty()).then(|| host.to_string())
}
