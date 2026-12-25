//! GitLab through the `glab` CLI. Pipelines and jobs come from `glab api`,
//! where `:id` is the current project.
//!
//! JSON shapes, as the GitLab API returns them:
//! - `projects/:id/pipelines?sha=<sha>`: `[{"id","status","sha","web_url"}]`, newest first
//! - `projects/:id/pipelines/<id>/jobs`: `[{"id","name","stage","status","failure_reason","allow_failure","started_at","finished_at","web_url"}]`
//! - `glab mr view <n> --output json`: `{"iid","web_url","sha","state","draft","has_conflicts","detailed_merge_status"}`

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::*;
use crate::foundry::git::worktrees::SystemGit;
use crate::prs::gated_merge::{self, MergeTarget};
use crate::prs::glab::{failure_kind, pipeline_status};
use crate::prs::remote::{is_run_url, is_safe_change_url};
use crate::prs::runner::CliRunner;
use crate::sanitize::clean;

const MAX_LOG_JOBS: usize = 5;

pub struct GlabCli<G: GitRunner = SystemGit> {
    repo: PathBuf,
    remote: Remote,
    runner: CliRunner,
    merge_runner: CliRunner,
    git: G,
}

impl GlabCli<SystemGit> {
    /// The host's `glab` and git, for the repository at `repo`.
    pub fn system(repo: PathBuf, remote: Remote) -> Self {
        Self::new(
            repo,
            remote,
            crate::prs::glab::default_runner(),
            gated_merge::default_merge_runner(VcsProvider::GitLab),
            SystemGit,
        )
    }
}

#[derive(Deserialize)]
struct Pipeline {
    id: u64,
    #[serde(default)]
    sha: Option<String>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    stage: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    failure_reason: Option<String>,
    #[serde(default)]
    allow_failure: bool,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    finished_at: Option<String>,
    #[serde(default)]
    web_url: String,
}

#[derive(Deserialize)]
struct MrView {
    iid: u64,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    detailed_merge_status: String,
}

impl<G: GitRunner> GlabCli<G> {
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
            .map_err(|e| ForgeError::Cli(crate::prs::glab::failure_reason(e)))?;
        if out.code != 0 {
            return Err(ForgeError::Cli(crate::prs::glab::exit_reason(&out.stderr)));
        }
        Ok(out.stdout)
    }

    fn json<T: DeserializeOwned>(&self, args: &[&str]) -> Result<T, ForgeError> {
        serde_json::from_str(&self.run(args)?).map_err(|_| ForgeError::Cli("invalid_output"))
    }

    fn view(&self, pr: u64) -> Result<MrView, ForgeError> {
        check_pr(pr)?;
        let n = pr.to_string();
        let view: MrView = self.json(&["mr", "view", &n, "--output", "json"])?;
        let head_ok = view.sha.as_deref().is_some_and(is_commit_sha);
        if view.iid != pr || !head_ok {
            return Err(ForgeError::Cli("invalid_output"));
        }
        Ok(view)
    }

    fn jobs(&self, pipeline: u64) -> Result<Vec<Job>, ForgeError> {
        self.json(&[
            "api",
            &format!("projects/:id/pipelines/{pipeline}/jobs?per_page=100"),
        ])
    }

    fn latest_pipeline(&self, query: &str) -> Result<Option<Pipeline>, ForgeError> {
        let pipelines: Vec<Pipeline> =
            self.json(&["api", &format!("projects/:id/pipelines?{query}&per_page=1")])?;
        Ok(pipelines.into_iter().next())
    }

    fn link(&self, url: String) -> String {
        if is_run_url(&self.remote, &url) {
            url
        } else {
            String::new()
        }
    }

    fn check(&self, pipeline: u64, job: Job) -> Check {
        let raw = pipeline_status(&job.status);
        let allowed = raw == CiStatus::Failed && job.allow_failure;
        let status = if allowed { CiStatus::Passed } else { raw };
        let time = |t: Option<String>| t.filter(|t| !t.is_empty()).map(|t| clean(&t));
        Check {
            id: job.id.to_string(),
            run_id: pipeline.to_string(),
            name: clean(&job.name),
            workflow: clean(&job.stage),
            status,
            conclusion: Some(if allowed {
                "allowed_failure".to_string()
            } else {
                clean(&job.status)
            }),
            failure: (status == CiStatus::Failed)
                .then(|| failure_kind(job.failure_reason.as_deref().unwrap_or(""))),
            started_at: time(job.started_at),
            completed_at: time(job.finished_at),
            url: self.link(job.web_url),
        }
    }
}

impl<G: GitRunner + 'static> ForgeClient for GlabCli<G> {
    fn provider(&self) -> VcsProvider {
        VcsProvider::GitLab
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
        let body = format!("--description={}", outbound(&request.body, MAX_POST_BYTES));
        let mut args = vec![
            "mr",
            "create",
            "--source-branch",
            &request.head,
            "--target-branch",
            &request.base,
            &title,
            &body,
            "--yes",
        ];
        if request.draft {
            args.push("--draft");
        }
        let out = self.run(&args)?;
        let number = out
            .split_whitespace()
            .rev()
            .find(|word| is_safe_change_url(&self.remote, word))
            .and_then(|url| url.rsplit('/').next())
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or(ForgeError::Cli("invalid_output"))?;
        let view = self.view(number)?;
        if !is_safe_change_url(&self.remote, &view.web_url) {
            return Err(ForgeError::Cli("invalid_output"));
        }
        Ok(PrInfo {
            number,
            url: view.web_url,
            head_sha: view.sha.unwrap_or_default(),
        })
    }

    fn fetch_pr_ref(&self, pr: u64) -> Result<String, ForgeError> {
        fetch_ref(
            &self.git,
            &self.repo,
            pr,
            &format!("refs/merge-requests/{pr}/head"),
        )
    }

    fn post_review(&self, pr: u64, review: &ReviewPayload) -> Result<(), ForgeError> {
        check_pr(pr)?;
        let n = pr.to_string();
        let message = format!("--message={}", review_text(review));
        self.run(&["mr", "note", &n, &message])?;
        Ok(())
    }

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError> {
        check_head(head)?;
        let Some(pipeline) = self.latest_pipeline(&format!("sha={head}"))? else {
            return Ok(Vec::new());
        };
        Ok(self
            .jobs(pipeline.id)?
            .into_iter()
            .map(|job| self.check(pipeline.id, job))
            .collect())
    }

    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError> {
        let mut log = String::new();
        let failed = self
            .list_checks(head)?
            .into_iter()
            .filter(|c| c.status == CiStatus::Failed);
        for check in failed.take(MAX_LOG_JOBS) {
            let text = self.run(&["api", &format!("projects/:id/jobs/{}/trace", check.id)])?;
            log.push_str(&format!(
                "== {} / {} (job {}) ==\n{text}\n",
                check.workflow, check.name, check.id
            ));
        }
        Ok(inbound_log(&log))
    }

    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError> {
        let pipelines: BTreeSet<String> = self
            .list_checks(head)?
            .into_iter()
            .filter(|c| c.status == CiStatus::Failed)
            .map(|c| c.run_id)
            .collect();
        for id in &pipelines {
            self.run(&[
                "api",
                "--method",
                "POST",
                &format!("projects/:id/pipelines/{id}/retry"),
            ])?;
        }
        Ok(pipelines.len())
    }

    /// GitLab's MR view has no review decision, so it is read from the merge
    /// status: `not_approved` is a review still required.
    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError> {
        let view = self.view(pr)?;
        let status = view.detailed_merge_status.as_str();
        Ok(MergeState {
            open: view.state == "opened",
            draft: view.draft,
            mergeable: if view.has_conflicts || status == "conflict" {
                Mergeable::Conflicts
            } else if status == "mergeable" {
                Mergeable::Yes
            } else {
                Mergeable::Unknown
            },
            blocked: matches!(
                status,
                "blocked_status"
                    | "not_approved"
                    | "requested_changes"
                    | "discussions_not_resolved"
                    | "external_status_checks"
            ),
            review: match status {
                "not_approved" => ReviewDecision::Required,
                "requested_changes" => ReviewDecision::ChangesRequested,
                _ => ReviewDecision::None,
            },
            head_sha: view.sha.unwrap_or_default(),
        })
    }

    async fn merge_pr<D: FoundryDb>(
        &self,
        repo: &Repo<D>,
        evidence: &MergeGateEvidence,
    ) -> Result<MergeReceipt, ForgeError> {
        if evidence.provider != VcsProvider::GitLab {
            return Err(ForgeError::InvalidInput("provider"));
        }
        let target = MergeTarget {
            repo: &self.repo,
            remote: &self.remote,
        };
        Ok(gated_merge::execute_auto_merge(repo, &target, evidence, &self.merge_runner).await?)
    }

    /// The newest pipeline on `branch`, and in it the job named `workflow`.
    fn poll_deploy_workflow(
        &self,
        workflow: &str,
        branch: &str,
    ) -> Result<Option<DeployRun>, ForgeError> {
        check_workflow(workflow)?;
        check_base(branch)?;
        let Some(pipeline) = self.latest_pipeline(&format!("ref={branch}"))? else {
            return Ok(None);
        };
        let job = self
            .jobs(pipeline.id)?
            .into_iter()
            .filter(|job| job.name == workflow)
            .max_by_key(|job| job.id);
        Ok(job.map(|job| DeployRun {
            id: job.id.to_string(),
            status: pipeline_status(&job.status),
            head_sha: pipeline.sha.filter(|sha| is_commit_sha(sha)),
            url: self.link(job.web_url),
        }))
    }
}
