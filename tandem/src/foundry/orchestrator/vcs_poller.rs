//! Copies the state of Foundry pull or merge requests and their CI runs from
//! GitHub and GitLab into the Foundry database.
//!
//! Only work the Foundry owns is tracked: a request whose head branch is a
//! task's branch, or a `foundry/sprint-*` / `foundry/hotfix-*` branch. The
//! integrator's own verdicts (`review_status`, `staging_status`) are never
//! overwritten, except that a new head commit voids the earlier review and staging
//! verdicts. A request found merged also finishes its task.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::foundry::git::refs::is_foundry_branch;
use crate::foundry::orchestrator::merge::record_forge_merges;
use crate::foundry::store::models::{
    PrState, PullRequestRecord, RunnerType, TaskRecord, VcsProvider as DbProvider, WorkerRunRecord,
};
use crate::foundry::store::repo::{Repo, sha256_hex};
use crate::foundry::store::{FoundryDb, FoundryDbError};
use crate::prs::remote::{self, Remote};
use crate::prs::repos::{self, RepoRef};
use crate::prs::{
    ChecksSummary, CiFailureKind, CiRunItem, CiStatus, MAX_CONCURRENT_REPOS, PrItem,
    PrState as ItemState, Runners, StateFilter, VcsProvider, gh, glab,
};

const MAX_SKIPPED_POLLS: u32 = 8;
const PENDING: &str = "PENDING";
/// The review of a commit that a newer one has replaced.
const OUTDATED: &str = "OUTDATED";

#[derive(Debug, thiserror::Error)]
pub enum PollError {
    #[error("storage: {0}")]
    Storage(String),
    #[error("a repository poll did not finish")]
    Worker,
}

fn storage(error: FoundryDbError) -> PollError {
    PollError::Storage(error.to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollReport {
    pub repos_polled: usize,
    pub repos_skipped: usize,
    pub prs_tracked: usize,
    pub runs_recorded: usize,
    /// Repository name and a coarse reason.
    pub unavailable: Vec<(String, &'static str)>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Backoff {
    failures: u32,
    skip: u32,
}

struct Snapshot {
    provider: VcsProvider,
    prs: Vec<PrItem>,
    runs: HashMap<String, Vec<CiRunItem>>,
}

pub struct VcsPoller<D: FoundryDb> {
    repo: Repo<D>,
    workspace: PathBuf,
    runners: Runners,
    backoff: Mutex<HashMap<PathBuf, Backoff>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

fn repo_hash(path: &std::path::Path) -> String {
    sha256_hex(path.to_string_lossy().as_bytes())[..8].to_string()
}

fn provider_name(provider: VcsProvider) -> &'static str {
    match provider {
        VcsProvider::GitHub => "github",
        VcsProvider::GitLab => "gitlab",
    }
}

fn pr_id(provider: VcsProvider, number: u64, hash: &str) -> String {
    format!("pr-{}-{number}-{hash}", provider_name(provider))
}

/// The record id of request `number` in the repository at `repo`, the one the
/// poller refreshes.
pub fn pull_request_id(provider: VcsProvider, number: u64, repo: &Path) -> String {
    pr_id(provider, number, &repo_hash(repo))
}

fn run_id(provider: VcsProvider, external: &str, hash: &str) -> String {
    format!("run-{}-{external}-{hash}", provider_name(provider))
}

/// `(provider, number)` of a record id made by [`pr_id`] for this repository.
fn number_in<'a>(id: &'a str, hash: &str) -> Option<(&'a str, u64)> {
    let body = id
        .strip_prefix("pr-")?
        .strip_suffix(hash)?
        .strip_suffix('-')?;
    let (provider, number) = body.split_once('-')?;
    Some((provider, number.parse().ok()?))
}

/// The workspace repository a tracked request belongs to.
pub fn repository_of(workspace: &Path, pr_id: &str) -> Option<RepoRef> {
    repos::discover(workspace)
        .into_iter()
        .find(|repo| number_in(pr_id, &repo_hash(&repo.path)).is_some())
}

fn ci_label(checks: &ChecksSummary) -> &'static str {
    if checks.failing > 0 {
        "FAILED"
    } else if checks.total == 0 {
        "NONE"
    } else if checks.passed == checks.total {
        "PASSED"
    } else {
        PENDING
    }
}

fn run_label(status: CiStatus) -> &'static str {
    match status {
        CiStatus::Pending => PENDING,
        CiStatus::Running => "RUNNING",
        CiStatus::Passed => "PASSED",
        CiStatus::Failed => "FAILED",
        CiStatus::Canceled => "CANCELED",
        CiStatus::Manual => "MANUAL",
    }
}

fn failure_label(kind: CiFailureKind) -> &'static str {
    match kind {
        CiFailureKind::CodeDefect => "CODE_DEFECT",
        CiFailureKind::RunnerInfra => "RUNNER_INFRA",
        CiFailureKind::AuthOrQuota => "AUTH_OR_QUOTA",
        CiFailureKind::Unknown => "UNKNOWN",
    }
}

fn db_provider(provider: VcsProvider) -> DbProvider {
    match provider {
        VcsProvider::GitHub => DbProvider::Github,
        VcsProvider::GitLab => DbProvider::Gitlab,
    }
}

fn db_state(state: ItemState) -> PrState {
    match state {
        ItemState::Open => PrState::Open,
        ItemState::Merged => PrState::Merged,
        ItemState::Closed => PrState::Closed,
    }
}

fn is_tracked(pr: &PrItem, branches: &HashSet<String>) -> bool {
    pr.head_branch
        .as_deref()
        .is_some_and(|b| branches.contains(b) || is_foundry_branch(b))
}

/// Copies what the host says onto a stored record. The review and staging
/// verdicts belong to their writers; a new head commit voids them.
fn refresh(stored: &mut PullRequestRecord, seen: &PullRequestRecord) {
    if stored.head_sha != seen.head_sha {
        let approved = matches!(stored.review_status.as_str(), "APPROVED" | OUTDATED);
        stored.review_status = if approved { OUTDATED } else { PENDING }.to_string();
        stored.staging_status = PENDING.to_string();
        stored.open_review_issues = None;
    }
    stored.task = seen.task.clone().or_else(|| stored.task.take());
    stored.provider = seen.provider;
    stored.pr_number = seen.pr_number;
    stored.url.clone_from(&seen.url);
    stored.head_branch.clone_from(&seen.head_branch);
    stored.head_sha.clone_from(&seen.head_sha);
    stored.ci_status.clone_from(&seen.ci_status);
    stored.state = seen.state;
}

fn snapshot(
    repo: &RepoRef,
    runners: &Runners,
    branches: &HashSet<String>,
    open_ids: &HashSet<String>,
) -> Result<Snapshot, &'static str> {
    let origin = remote::origin(&repo.path);
    let provider = origin.as_ref().map_or(VcsProvider::GitHub, |o| o.provider);
    let hash = repo_hash(&repo.path);

    let open = crate::prs::fetch_items(repo, origin.as_ref(), StateFilter::Open, runners)?;
    let listed: HashSet<u64> = open.iter().map(|pr| pr.number).collect();
    let mut prs: Vec<PrItem> = open
        .into_iter()
        .filter(|pr| is_tracked(pr, branches))
        .collect();

    let gone: HashSet<u64> = open_ids
        .iter()
        .filter_map(|id| number_in(id, &hash))
        .filter(|(name, number)| *name == provider_name(provider) && !listed.contains(number))
        .map(|(_, number)| number)
        .collect();
    if !gone.is_empty()
        && let Ok(closed) =
            crate::prs::fetch_items(repo, origin.as_ref(), StateFilter::Closed, runners)
    {
        prs.extend(closed.into_iter().filter(|pr| gone.contains(&pr.number)));
    }

    let fallback = Remote {
        provider,
        host: "github.com".to_string(),
    };
    let origin = origin.unwrap_or(fallback);
    let mut runs: HashMap<String, Vec<CiRunItem>> = HashMap::new();
    for pr in prs.iter().filter(|pr| pr.state == ItemState::Open) {
        let Some(branch) = pr.head_branch.as_deref() else {
            continue;
        };
        if runs.contains_key(branch) {
            continue;
        }
        let found = match provider {
            VcsProvider::GitHub => gh::list_ci_runs(&repo.path, &origin, Some(branch), &runners.gh),
            VcsProvider::GitLab => {
                glab::list_ci_runs(&repo.path, &origin, Some(branch), &runners.glab)
                    .map_err(|e| e.0)
            }
        };
        runs.insert(branch.to_string(), found.unwrap_or_default());
    }
    Ok(Snapshot {
        provider,
        prs,
        runs,
    })
}

impl<D: FoundryDb> VcsPoller<D> {
    pub fn new(repo: Repo<D>, workspace: PathBuf, runners: Runners) -> Self {
        Self {
            repo,
            workspace,
            runners,
            backoff: Mutex::new(HashMap::new()),
        }
    }

    /// Repositories that failed are skipped for 1, 2, 4 and then at most 8 polls.
    fn due(&self, repos: Vec<RepoRef>) -> (Vec<RepoRef>, usize) {
        let mut backoff = locked(&self.backoff);
        let mut skipped = 0;
        let due = repos
            .into_iter()
            .filter(|repo| match backoff.get_mut(&repo.path) {
                Some(state) if state.skip > 0 => {
                    state.skip -= 1;
                    skipped += 1;
                    false
                }
                _ => true,
            })
            .collect();
        (due, skipped)
    }

    fn settle(&self, path: &PathBuf, failed: bool) {
        let mut backoff = locked(&self.backoff);
        if !failed {
            backoff.remove(path);
            return;
        }
        let state = backoff.entry(path.clone()).or_default();
        state.failures += 1;
        state.skip = (1u32 << (state.failures - 1).min(3)).min(MAX_SKIPPED_POLLS);
    }

    pub async fn poll_once(&self) -> Result<PollReport, PollError> {
        let report = self.copy_from_forges().await?;
        record_forge_merges(&self.repo)
            .await
            .map_err(|error| PollError::Storage(error.to_string()))?;
        Ok(report)
    }

    async fn copy_from_forges(&self) -> Result<PollReport, PollError> {
        let (due, skipped) = self.due(repos::discover(&self.workspace));
        let mut report = PollReport {
            repos_skipped: skipped,
            ..PollReport::default()
        };
        if due.is_empty() {
            return Ok(report);
        }

        let tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        let by_branch: HashMap<String, TaskRecord> = tasks
            .into_iter()
            .filter_map(|t| t.branch_name.clone().map(|b| (b, t)))
            .collect();
        let branches: HashSet<String> = by_branch.keys().cloned().collect();
        let open_ids: HashSet<String> = self
            .repo
            .list::<PullRequestRecord>()
            .await
            .map_err(storage)?
            .into_iter()
            .filter(|pr| pr.state == PrState::Open)
            .map(|pr| pr.id)
            .collect();

        let runners = self.runners.clone();
        let work = due.clone();
        let results: Vec<Result<Snapshot, &'static str>> = tokio::task::spawn_blocking(move || {
            let mut all = Vec::with_capacity(work.len());
            for chunk in work.chunks(MAX_CONCURRENT_REPOS) {
                let batch: Vec<Result<Snapshot, &'static str>> = std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|repo| scope.spawn(|| snapshot(repo, &runners, &branches, &open_ids)))
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().unwrap_or(Err("cli_failed")))
                        .collect()
                });
                all.extend(batch);
            }
            all
        })
        .await
        .map_err(|_| PollError::Worker)?;

        for (repo, result) in due.iter().zip(results) {
            self.settle(&repo.path, result.is_err());
            match result {
                Ok(snapshot) => {
                    report.repos_polled += 1;
                    let hash = repo_hash(&repo.path);
                    self.record(&snapshot, &hash, &by_branch, &mut report)
                        .await?;
                }
                Err(reason) => report.unavailable.push((repo.name.clone(), reason)),
            }
        }
        Ok(report)
    }

    async fn record(
        &self,
        snapshot: &Snapshot,
        hash: &str,
        by_branch: &HashMap<String, TaskRecord>,
        report: &mut PollReport,
    ) -> Result<(), PollError> {
        for item in &snapshot.prs {
            let Some(branch) = item.head_branch.clone() else {
                continue;
            };
            let task = by_branch.get(&branch);
            let id = pr_id(snapshot.provider, item.number, hash);
            let head_sha = item.head_sha.clone().unwrap_or_default();
            let incoming = PullRequestRecord {
                id: id.clone(),
                task: task.map(|t| t.id.clone()),
                provider: db_provider(snapshot.provider),
                pr_number: item.number,
                url: item.url.clone(),
                head_branch: branch.clone(),
                head_sha: head_sha.clone(),
                ci_status: ci_label(&item.checks).to_string(),
                review_status: PENDING.to_string(),
                staging_status: PENDING.to_string(),
                state: db_state(item.state),
                review_rounds: 0,
                open_review_issues: None,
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
            };
            match self
                .repo
                .get::<PullRequestRecord>(&id)
                .await
                .map_err(storage)?
            {
                None => self.repo.put(incoming).await.map_err(storage)?,
                Some(existing) => {
                    let mut next = existing.clone();
                    refresh(&mut next, &incoming);
                    if next != existing {
                        // Applied to the stored record, so a verdict written since
                        // the read above survives.
                        self.repo
                            .update::<PullRequestRecord>(&id, |p| refresh(p, &incoming))
                            .await
                            .map_err(storage)?;
                    }
                }
            }
            report.prs_tracked += 1;

            let (Some(task), Some(runs)) = (task, snapshot.runs.get(&branch)) else {
                continue;
            };
            for run in runs
                .iter()
                .filter(|r| r.head_sha.as_deref() == Some(head_sha.as_str()))
            {
                report.runs_recorded += self.record_run(snapshot.provider, hash, task, run).await?;
            }
        }
        Ok(())
    }

    async fn record_run(
        &self,
        provider: VcsProvider,
        hash: &str,
        task: &TaskRecord,
        run: &CiRunItem,
    ) -> Result<usize, PollError> {
        let id = run_id(provider, &run.external_run_id, hash);
        let record = WorkerRunRecord {
            id: id.clone(),
            task: task.id.clone(),
            sprint: task.sprint.clone(),
            runner_type: match provider {
                VcsProvider::GitHub => RunnerType::GithubActions,
                VcsProvider::GitLab => RunnerType::GitlabCi,
            },
            external_run_id: Some(run.external_run_id.clone()),
            status: run_label(run.status).to_string(),
            tokens_used: 0,
            cost_usd: 0.0,
            log_path: None,
            failure_kind: run.failure.map(|k| failure_label(k).to_string()),
            route: None,
            cost_source: None,
        };
        let existing = self
            .repo
            .get::<WorkerRunRecord>(&id)
            .await
            .map_err(storage)?;
        if existing.as_ref() != Some(&record) {
            self.repo.put(record).await.map_err(storage)?;
        }
        Ok(1)
    }
}
