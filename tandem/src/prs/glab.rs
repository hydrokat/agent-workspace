//! GitLab merge requests and pipelines through the `glab` CLI.
//!
//! Flags follow the `glab` reference: `mr list` is open-only unless `--closed`
//! or `--merged` is given, JSON comes from `--output json`, and job failure
//! reasons are only available through `glab api` on the pipeline's jobs.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::gh::is_commit_sha;
use super::model::{
    ChecksSummary, CiFailureKind, CiRunItem, CiStatus, PrItem, PrState, StateFilter, VcsProvider,
};
use super::remote::{Remote, is_run_url, is_safe_branch, is_safe_change_url};
use super::runner::{CLI_TIMEOUT, CliRunner, MAX_OUTPUT_BYTES, RunError, command_runner};
use crate::sanitize::clean;

const MR_LIMIT: &str = "50";
const PIPELINE_LIMIT: &str = "100";
const RUN_LIMIT: &str = "20";
const MAX_CLASSIFIED_RUNS: usize = 3;

/// A coarse, user-safe reason: never raw `glab` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlabError(pub &'static str);

pub fn default_runner() -> CliRunner {
    command_runner(PathBuf::from("glab"), CLI_TIMEOUT, MAX_OUTPUT_BYTES)
}

pub fn failure_reason(error: RunError) -> &'static str {
    match error {
        RunError::NotFound => "glab_missing",
        RunError::Timeout => "timeout",
        RunError::TooLarge => "invalid_output",
        RunError::Io => "glab_failed",
    }
}

pub fn exit_reason(stderr: &str) -> &'static str {
    let lower = stderr.to_lowercase();
    if lower.contains("glab auth login")
        || lower.contains("401 unauthorized")
        || lower.contains("not logged in")
        || lower.contains("authentication")
        || lower.contains("invalid token")
    {
        "glab_not_authenticated"
    } else if lower.contains("no git remotes")
        || lower.contains("none of the git remotes")
        || lower.contains("404 project not found")
        || lower.contains("not a git repository")
    {
        "no_gitlab_remote"
    } else {
        "glab_failed"
    }
}

fn run(repo: &Path, runner: &CliRunner, args: &[&str]) -> Result<String, GlabError> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let out = runner(repo, &args).map_err(|e| GlabError(failure_reason(e)))?;
    if out.code != 0 {
        return Err(GlabError(exit_reason(&out.stderr)));
    }
    Ok(out.stdout)
}

fn parse<T: for<'de> Deserialize<'de>>(stdout: &str) -> Result<T, GlabError> {
    serde_json::from_str(stdout).map_err(|_| GlabError("invalid_output"))
}

#[derive(Debug, Deserialize)]
struct GlAuthor {
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GlPipelineRef {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct GlMr {
    iid: u64,
    title: String,
    author: Option<GlAuthor>,
    state: String,
    #[serde(default)]
    draft: bool,
    web_url: String,
    created_at: String,
    closed_at: Option<String>,
    merged_at: Option<String>,
    sha: Option<String>,
    source_branch: Option<String>,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
    head_pipeline: Option<GlPipelineRef>,
    pipeline: Option<GlPipelineRef>,
}

#[derive(Debug, Deserialize)]
struct GlPipeline {
    id: u64,
    status: String,
    #[serde(rename = "ref", default)]
    branch: String,
    sha: Option<String>,
    #[serde(default)]
    web_url: String,
}

#[derive(Debug, Deserialize)]
struct GlJob {
    status: String,
    failure_reason: Option<String>,
    #[serde(default)]
    allow_failure: bool,
}

fn state_of(raw: &str, merged_at: Option<&String>) -> PrState {
    match raw {
        "merged" => PrState::Merged,
        "closed" => PrState::Closed,
        _ if merged_at.is_some() => PrState::Merged,
        _ => PrState::Open,
    }
}

fn to_item(mr: GlMr, remote: &Remote) -> Option<PrItem> {
    if !is_safe_change_url(remote, &mr.web_url) {
        return None;
    }
    // A fork chooses its own branch names, so they never match a task.
    let from_fork = mr.source_project_id != mr.target_project_id;
    Some(PrItem {
        provider: VcsProvider::GitLab,
        head_sha: mr.sha.filter(|sha| is_commit_sha(sha)),
        head_branch: mr.source_branch.filter(|b| !from_fork && is_safe_branch(b)),
        number: mr.iid,
        title: clean(&mr.title),
        author: clean(&mr.author.and_then(|a| a.username).unwrap_or_default()),
        state: state_of(&mr.state, mr.merged_at.as_ref()),
        is_draft: mr.draft,
        url: mr.web_url,
        created_at: mr.created_at,
        closed_at: mr.closed_at,
        merged_at: mr.merged_at,
        checks: ChecksSummary::default(),
    })
}

pub fn pipeline_status(raw: &str) -> CiStatus {
    match raw {
        "success" => CiStatus::Passed,
        "failed" => CiStatus::Failed,
        "running" => CiStatus::Running,
        "canceled" | "canceling" | "skipped" => CiStatus::Canceled,
        "manual" => CiStatus::Manual,
        _ => CiStatus::Pending,
    }
}

fn pipeline_checks(status: CiStatus) -> ChecksSummary {
    let mut checks = ChecksSummary {
        total: 1,
        ..ChecksSummary::default()
    };
    match status {
        CiStatus::Passed => checks.passed = 1,
        CiStatus::Failed | CiStatus::Canceled => checks.failing = 1,
        CiStatus::Pending | CiStatus::Running | CiStatus::Manual => checks.pending = 1,
    }
    checks
}

pub fn failure_kind(reason: &str) -> CiFailureKind {
    match reason {
        "script_failure" => CiFailureKind::CodeDefect,
        "runner_system_failure"
        | "stuck_or_timeout_failure"
        | "runner_unsupported"
        | "scheduler_failure"
        | "no_matching_runner" => CiFailureKind::RunnerInfra,
        "ci_quota_exceeded" | "user_blocked" => CiFailureKind::AuthOrQuota,
        _ => CiFailureKind::Unknown,
    }
}

fn job_checks(jobs: &[GlJob]) -> ChecksSummary {
    let mut checks = ChecksSummary {
        total: jobs.len() as u32,
        ..ChecksSummary::default()
    };
    for job in jobs {
        match (job.status.as_str(), job.allow_failure) {
            ("success" | "skipped", _) | ("failed" | "manual", true) => checks.passed += 1,
            ("failed" | "canceled" | "canceling", _) => checks.failing += 1,
            _ => checks.pending += 1,
        }
    }
    checks
}

fn pipeline_jobs(repo: &Path, id: u64, runner: &CliRunner) -> Result<Vec<GlJob>, GlabError> {
    let path = format!("projects/:id/pipelines/{id}/jobs?per_page=100");
    parse(&run(repo, runner, &["api", &path])?)
}

/// A failed pipeline is a code defect if any job failed on its script, otherwise
/// the first recognised infrastructure or quota reason decides.
fn classify_jobs(jobs: &[GlJob]) -> (CiFailureKind, Option<String>) {
    let reasons: Vec<&str> = jobs
        .iter()
        .filter(|j| j.status == "failed" && !j.allow_failure)
        .filter_map(|j| j.failure_reason.as_deref())
        .collect();
    for kind in [
        CiFailureKind::CodeDefect,
        CiFailureKind::AuthOrQuota,
        CiFailureKind::RunnerInfra,
    ] {
        if let Some(reason) = reasons.iter().find(|r| failure_kind(r) == kind) {
            return (kind, Some(clean(reason)));
        }
    }
    (CiFailureKind::Unknown, reasons.first().map(|r| clean(r)))
}

pub fn list_mrs(
    repo: &Path,
    remote: &Remote,
    filter: StateFilter,
    runner: &CliRunner,
) -> Result<Vec<PrItem>, GlabError> {
    let selections: &[Option<&str>] = match filter {
        StateFilter::Open => &[None],
        StateFilter::Closed => &[Some("--closed"), Some("--merged")],
    };
    let mut items: Vec<PrItem> = Vec::new();
    for selection in selections {
        let mut args = vec!["mr", "list", "--output", "json", "--per-page", MR_LIMIT];
        args.extend(selection);
        let raw: Vec<GlMr> = parse(&run(repo, runner, &args)?)?;
        items.extend(raw.into_iter().filter_map(|mr| to_item(mr, remote)));
    }

    if filter == StateFilter::Closed {
        items.sort_by_key(|pr| {
            std::cmp::Reverse(
                pr.merged_at
                    .clone()
                    .or_else(|| pr.closed_at.clone())
                    .unwrap_or_else(|| pr.created_at.clone()),
            )
        });
        items.truncate(MR_LIMIT.parse().unwrap_or(50));
    }

    if !items.is_empty() {
        attach_pipeline_checks(repo, runner, &mut items);
    }
    Ok(items)
}

/// One pipeline listing covers every merge request; a failure only leaves the
/// checks empty.
fn attach_pipeline_checks(repo: &Path, runner: &CliRunner, items: &mut [PrItem]) {
    let args = [
        "ci",
        "list",
        "--output",
        "json",
        "--per-page",
        PIPELINE_LIMIT,
    ];
    let Ok(stdout) = run(repo, runner, &args) else {
        return;
    };
    let Ok(pipelines) = parse::<Vec<GlPipeline>>(&stdout) else {
        return;
    };
    for item in items {
        let Some(sha) = item.head_sha.as_deref() else {
            continue;
        };
        if let Some(latest) = pipelines.iter().find(|p| p.sha.as_deref() == Some(sha)) {
            item.checks = pipeline_checks(pipeline_status(&latest.status));
        }
    }
}

pub fn view_mr(
    repo: &Path,
    remote: &Remote,
    iid: u64,
    runner: &CliRunner,
) -> Result<PrItem, GlabError> {
    let iid_arg = iid.to_string();
    let raw: GlMr = parse(&run(
        repo,
        runner,
        &["mr", "view", &iid_arg, "--output", "json"],
    )?)?;
    let pipeline_id = raw
        .head_pipeline
        .as_ref()
        .or(raw.pipeline.as_ref())
        .map(|p| p.id);
    let mut item = to_item(raw, remote).ok_or(GlabError("invalid_output"))?;
    if let Some(id) = pipeline_id {
        item.checks = job_checks(&pipeline_jobs(repo, id, runner)?);
    }
    Ok(item)
}

pub fn list_ci_runs(
    repo: &Path,
    remote: &Remote,
    branch: Option<&str>,
    runner: &CliRunner,
) -> Result<Vec<CiRunItem>, GlabError> {
    if branch.is_some_and(|b| !is_safe_branch(b)) {
        return Err(GlabError("invalid_input"));
    }
    let mut args = vec!["ci", "list", "--output", "json", "--per-page", RUN_LIMIT];
    if let Some(branch) = branch {
        args.extend(["--ref", branch]);
    }
    let pipelines: Vec<GlPipeline> = parse(&run(repo, runner, &args)?)?;

    let mut classified = 0;
    let mut runs = Vec::with_capacity(pipelines.len());
    for pipeline in pipelines {
        let status = pipeline_status(&pipeline.status);
        let (failure, conclusion) =
            if status == CiStatus::Failed && classified < MAX_CLASSIFIED_RUNS {
                classified += 1;
                match pipeline_jobs(repo, pipeline.id, runner) {
                    Ok(jobs) => {
                        let (kind, reason) = classify_jobs(&jobs);
                        (Some(kind), reason)
                    }
                    Err(_) => (Some(CiFailureKind::Unknown), None),
                }
            } else if status == CiStatus::Failed {
                (Some(CiFailureKind::Unknown), None)
            } else {
                (None, None)
            };
        let url_ok = is_run_url(remote, &pipeline.web_url);
        runs.push(CiRunItem {
            provider: VcsProvider::GitLab,
            external_run_id: pipeline.id.to_string(),
            branch: clean(&pipeline.branch),
            head_sha: pipeline.sha.filter(|sha| is_commit_sha(sha)),
            status,
            conclusion: conclusion.or_else(|| Some(clean(&pipeline.status))),
            failure,
            url: if url_ok {
                pipeline.web_url
            } else {
                String::new()
            },
        });
    }
    Ok(runs)
}
