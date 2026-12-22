//! GitHub through the `gh` CLI.
//!
//! JSON shapes, as `gh` prints them:
//! - `gh run list --commit <sha> --json databaseId,workflowName,status,conclusion,url`
//! - `gh run view <id> --json jobs`: `{"jobs":[{"databaseId","name","status","conclusion","startedAt","completedAt","url"}]}`
//! - `gh pr view <n> --json state,isDraft,mergeable,mergeStateStatus,reviewDecision,headRefOid`

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::*;
use crate::foundry::git::worktrees::SystemGit;
use crate::prs::gated_merge::{self, MergeTarget};
use crate::prs::remote::{is_run_url, is_safe_change_url};
use crate::prs::runner::CliRunner;
use crate::sanitize::clean;

const RUN_LIMIT: &str = "20";
const MAX_LOG_RUNS: usize = 3;

pub struct GhCli<G: GitRunner = SystemGit> {
    repo: PathBuf,
    remote: Remote,
    runner: CliRunner,
    merge_runner: CliRunner,
    git: G,
}

impl GhCli<SystemGit> {
    /// The host's `gh` and git, for the repository at `repo`.
    pub fn system(repo: PathBuf, remote: Remote) -> Self {
        Self::new(
            repo,
            remote,
            crate::prs::gh::default_runner(),
            gated_merge::default_merge_runner(VcsProvider::GitHub),
            SystemGit,
        )
    }
}

impl<G: GitRunner + 'static> GhCli<G> {
    pub fn new(
        repo: PathBuf,
        remote: Remote,
        runner: CliRunner,
        merge_runner: CliRunner,
        git: G,
    ) -> Self {
        Self {
            repo,
            remote,
            runner,
            merge_runner,
            git,
        }
    }

    fn run(&self, args: &[&str]) -> Result<String, ForgeError> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let out = (self.runner)(&self.repo, &args)
            .map_err(|e| ForgeError::Cli(crate::prs::gh::failure_reason(e)))?;
        if out.code != 0 {
            return Err(ForgeError::Cli(crate::prs::gh::exit_reason(&out.stderr)));
        }
        Ok(out.stdout)
    }

    fn json<T: DeserializeOwned>(&self, args: &[&str]) -> Result<T, ForgeError> {
        serde_json::from_str(&self.run(args)?).map_err(|_| ForgeError::Cli("invalid_output"))
    }

    fn link(&self, url: String) -> String {
        if is_run_url(&self.remote, &url) {
            url
        } else {
            String::new()
        }
    }

    fn view(&self, pr: u64) -> Result<PrInfo, ForgeError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct View {
            number: u64,
            url: String,
            head_ref_oid: String,
        }
        let n = pr.to_string();
        let view: View = self.json(&["pr", "view", &n, "--json", "number,url,headRefOid"])?;
        check_head(&view.head_ref_oid).map_err(|_| ForgeError::Cli("invalid_output"))?;
        if view.number != pr || !is_safe_change_url(&self.remote, &view.url) {
            return Err(ForgeError::Cli("invalid_output"));
        }
        Ok(PrInfo {
            number: view.number,
            url: view.url,
            head_sha: view.head_ref_oid,
        })
    }

    fn failed_runs(&self, head: &str) -> Result<Vec<(String, String)>, ForgeError> {
        let mut seen = BTreeSet::new();
        Ok(self
            .list_checks(head)?
            .into_iter()
            .filter(|c| c.status == CiStatus::Failed)
            .filter(|c| seen.insert(c.run_id.clone()))
            .map(|c| (c.run_id, c.workflow))
            .collect())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunRow {
    database_id: u64,
    #[serde(default)]
    workflow_name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    head_sha: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobRow {
    database_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct Jobs {
    #[serde(default)]
    jobs: Vec<JobRow>,
}

/// A GitHub run or job status and conclusion as one status. A completed job
/// with a conclusion this does not know counts as failed.
pub fn status_of(status: &str, conclusion: &str) -> CiStatus {
    match status {
        "completed" => match conclusion {
            "success" | "skipped" | "neutral" => CiStatus::Passed,
            "cancelled" => CiStatus::Canceled,
            _ => CiStatus::Failed,
        },
        "in_progress" => CiStatus::Running,
        _ => CiStatus::Pending,
    }
}

fn time(value: Option<String>) -> Option<String> {
    value
        .filter(|t| !t.is_empty() && !t.starts_with("0001-"))
        .map(|t| clean(&t))
}

fn conclusion(value: Option<String>) -> Option<String> {
    value.filter(|c| !c.is_empty()).map(|c| clean(&c))
}

impl<G: GitRunner + 'static> ForgeClient for GhCli<G> {
    fn provider(&self) -> VcsProvider {
        VcsProvider::GitHub
    }

    fn push_branch(&self, worktree: &Path, branch: &str) -> Result<(), ForgeError> {
        push_foundry_branch(&self.git, worktree, branch)
    }

    fn create_pr(&self, request: &CreatePrRequest) -> Result<PrInfo, ForgeError> {
        if !is_foundry_branch(&request.head) {
            return Err(ForgeError::InvalidInput("branch"));
        }
        check_base(&request.base)?;
        let title = format!("--title={}", outbound_title(&request.title)?);
        let body = format!("--body={}", outbound(&request.body, MAX_POST_BYTES));
        let mut args = vec![
            "pr",
            "create",
            "--head",
            &request.head,
            "--base",
            &request.base,
            &title,
            &body,
        ];
        if request.draft {
            args.push("--draft");
        }
        let out = self.run(&args)?;
        let url = out
            .split_whitespace()
            .rev()
            .find(|word| is_safe_change_url(&self.remote, word))
            .ok_or(ForgeError::Cli("invalid_output"))?;
        let number = url
            .rsplit('/')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or(ForgeError::Cli("invalid_output"))?;
        self.view(number)
    }

    fn fetch_pr_ref(&self, pr: u64) -> Result<String, ForgeError> {
        fetch_ref(&self.git, &self.repo, pr, &format!("refs/pull/{pr}/head"))
    }

    fn post_review(&self, pr: u64, review: &ReviewPayload) -> Result<(), ForgeError> {
        check_pr(pr)?;
        let n = pr.to_string();
        let body = format!("--body={}", review_text(review));
        self.run(&["pr", "review", &n, "--comment", &body])?;
        Ok(())
    }

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError> {
        check_head(head)?;
        let runs: Vec<RunRow> = self.json(&[
            "run",
            "list",
            "--commit",
            head,
            "--limit",
            RUN_LIMIT,
            "--json",
            "databaseId,workflowName,status,conclusion,url",
        ])?;
        let mut checks = Vec::new();
        for run in runs {
            let run_id = run.database_id.to_string();
            let workflow = clean(&run.workflow_name);
            let jobs: Jobs = self.json(&["run", "view", &run_id, "--json", "jobs"])?;
            if jobs.jobs.is_empty() {
                let raw = run.conclusion.clone().unwrap_or_default();
                let status = status_of(&run.status, &raw);
                checks.push(Check {
                    id: run_id.clone(),
                    run_id,
                    name: workflow.clone(),
                    workflow,
                    status,
                    failure: (status == CiStatus::Failed)
                        .then(|| crate::prs::gh::failure_kind(&raw)),
                    conclusion: conclusion(run.conclusion),
                    started_at: None,
                    completed_at: None,
                    url: self.link(run.url),
                });
                continue;
            }
            for job in jobs.jobs {
                let raw = job.conclusion.clone().unwrap_or_default();
                let status = status_of(&job.status, &raw);
                checks.push(Check {
                    id: job.database_id.to_string(),
                    run_id: run_id.clone(),
                    name: clean(&job.name),
                    workflow: workflow.clone(),
                    status,
                    failure: (status == CiStatus::Failed)
                        .then(|| crate::prs::gh::failure_kind(&raw)),
                    conclusion: conclusion(job.conclusion),
                    started_at: time(job.started_at),
                    completed_at: time(job.completed_at),
                    url: self.link(job.url),
                });
            }
        }
        Ok(checks)
    }

    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError> {
        let mut log = String::new();
        for (run_id, workflow) in self.failed_runs(head)?.into_iter().take(MAX_LOG_RUNS) {
            let text = self.run(&["run", "view", &run_id, "--log-failed"])?;
            log.push_str(&format!("== {workflow} (run {run_id}) ==\n{text}\n"));
        }
        Ok(inbound_log(&log))
    }

    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError> {
        let runs = self.failed_runs(head)?;
        for (run_id, _) in &runs {
            self.run(&["run", "rerun", run_id, "--failed"])?;
        }
        Ok(runs.len())
    }

    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct View {
            state: String,
            #[serde(default)]
            is_draft: bool,
            #[serde(default)]
            mergeable: String,
            #[serde(default)]
            merge_state_status: String,
            #[serde(default)]
            review_decision: Option<String>,
            head_ref_oid: String,
        }
        check_pr(pr)?;
        let n = pr.to_string();
        let view: View = self.json(&[
            "pr",
            "view",
            &n,
            "--json",
            "state,isDraft,mergeable,mergeStateStatus,reviewDecision,headRefOid",
        ])?;
        check_head(&view.head_ref_oid).map_err(|_| ForgeError::Cli("invalid_output"))?;
        Ok(MergeState {
            open: view.state == "OPEN",
            draft: view.is_draft,
            mergeable: match view.mergeable.as_str() {
                "MERGEABLE" => Mergeable::Yes,
                "CONFLICTING" => Mergeable::Conflicts,
                _ => Mergeable::Unknown,
            },
            blocked: view.merge_state_status == "BLOCKED",
            review: match view.review_decision.as_deref() {
                Some("APPROVED") => ReviewDecision::Approved,
                Some("CHANGES_REQUESTED") => ReviewDecision::ChangesRequested,
                Some("REVIEW_REQUIRED") => ReviewDecision::Required,
                _ => ReviewDecision::None,
            },
            head_sha: view.head_ref_oid,
        })
    }

    async fn merge_pr<D: FoundryDb>(
        &self,
        repo: &Repo<D>,
        evidence: &MergeGateEvidence,
    ) -> Result<MergeReceipt, ForgeError> {
        if evidence.provider != VcsProvider::GitHub {
            return Err(ForgeError::InvalidInput("provider"));
        }
        let target = MergeTarget {
            repo: &self.repo,
            remote: &self.remote,
        };
        Ok(gated_merge::execute_auto_merge(repo, &target, evidence, &self.merge_runner).await?)
    }

    fn poll_deploy_workflow(
        &self,
        workflow: &str,
        branch: &str,
    ) -> Result<Option<DeployRun>, ForgeError> {
        check_workflow(workflow)?;
        check_base(branch)?;
        let workflow = format!("--workflow={workflow}");
        let runs: Vec<RunRow> = self.json(&[
            "run",
            "list",
            &workflow,
            "--branch",
            branch,
            "--limit",
            "1",
            "--json",
            "databaseId,status,conclusion,headSha,url",
        ])?;
        Ok(runs.into_iter().next().map(|run| DeployRun {
            id: run.database_id.to_string(),
            status: status_of(&run.status, run.conclusion.as_deref().unwrap_or("")),
            head_sha: run.head_sha.filter(|sha| is_commit_sha(sha)),
            url: self.link(run.url),
        }))
    }
}
