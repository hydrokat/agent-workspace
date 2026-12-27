//! The integrator: runs the review and CI loops for a pull or merge request and
//! decides when it may merge.
//!
//! Every step is idempotent for one head commit, so polling again never counts a
//! failure twice or asks the user the same question twice. Merging itself lives
//! in `prs::gated_merge`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::preempt::ORCHESTRATOR_SLOT;
use super::scheduler::MAX_RETRIES;
use crate::factory::argv::{has_control_chars, wraps_a_shell};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};
use crate::prs::gated_merge::{
    self, MergeError, MergeGateEvidence, MergeReceipt, MergeTarget, StagingGate,
};
use crate::prs::runner::{CliRun, CliRunner, RunError, command_runner};
use crate::prs::{CiFailureKind, CiRunItem, CiStatus, VcsProvider as ItemProvider};

/// A runner job may run for at most an hour; longer work is split and chained.
pub const JOB_CAP: Duration = Duration::from_secs(3600);
const ARTIFACT_MAX_AGE_SECS: f64 = 7.0 * 86_400.0;
const REVIEW_ROUND: &str = "integrator.review_round";
const CI_REMEDIATION: &str = "integrator.ci_remediation";
const RUNNER_REBOOT: &str = "integrator.runner_reboot";
const JOB_OVER_CAP: &str = "integrator.job_over_cap";

#[derive(Debug, thiserror::Error)]
pub enum IntegratorError {
    #[error("storage: {0}")]
    Storage(String),
    #[error("{0} was not found")]
    NotFound(String),
    #[error("the request is not open")]
    NotOpen,
    #[error("the head commit changed since it was reviewed")]
    HeadMoved,
    #[error("unusable runner reboot command: {0}")]
    InvalidReboot(&'static str),
    #[error(transparent)]
    Merge(#[from] MergeError),
}

fn storage(error: FoundryDbError) -> IntegratorError {
    IntegratorError::Storage(error.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a runner job may take at most 1 hour: split it into chained jobs")]
pub struct JobCapExceeded;

pub fn check_job_duration(duration: Duration) -> Result<(), JobCapExceeded> {
    if duration > JOB_CAP {
        return Err(JobCapExceeded);
    }
    Ok(())
}

/// An argv that runs one program directly: no shell and no wrapper that can
/// start one, and no control characters.
pub fn validate_reboot_cmd(argv: &[String]) -> Result<(), IntegratorError> {
    if argv.first().is_none_or(|program| program.is_empty()) {
        return Err(IntegratorError::InvalidReboot("empty command"));
    };
    if has_control_chars(argv) {
        return Err(IntegratorError::InvalidReboot("control characters"));
    }
    if wraps_a_shell(argv) {
        return Err(IntegratorError::InvalidReboot(
            "shell wrappers are not allowed",
        ));
    }
    Ok(())
}

pub type RebootRunner = Arc<dyn Fn(&[String]) -> Result<CliRun, RunError> + Send + Sync>;

#[derive(Debug, Clone)]
pub struct IntegratorConfig {
    runner_reboot_cmd: Option<Vec<String>>,
    pub reboot_timeout: Duration,
}

impl Default for IntegratorConfig {
    fn default() -> Self {
        Self {
            runner_reboot_cmd: None,
            reboot_timeout: Duration::from_secs(60),
        }
    }
}

impl IntegratorConfig {
    pub fn new(runner_reboot_cmd: Option<Vec<String>>) -> Result<Self, IntegratorError> {
        if let Some(argv) = &runner_reboot_cmd {
            validate_reboot_cmd(argv)?;
        }
        Ok(Self {
            runner_reboot_cmd,
            ..Self::default()
        })
    }
}

fn system_reboot_runner(timeout: Duration) -> RebootRunner {
    Arc::new(move |argv| {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let runner = command_runner(PathBuf::from(&argv[0]), timeout, 64 * 1024);
        runner(&cwd, &argv[1..])
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Work {
    pub message_id: String,
    pub kind: MessageKind,
    pub task: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFinding {
    pub id: String,
    pub text: String,
    pub remediations: Vec<String>,
    pub vague: bool,
}

impl ReviewFinding {
    /// A finding the user must choose a path for.
    fn needs_user(&self) -> bool {
        self.vague || self.remediations.len() >= 2
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    Approved,
    Remediate {
        findings: Vec<String>,
    },
    NeedsUser {
        question_ids: Vec<String>,
        remediate: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiDecision {
    Green,
    Wait,
    Remediate,
    CircuitBreaker,
    Rebooted,
    SplitJob,
    Paused { question: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CiArtifact {
    pub id: String,
    pub created_at: f64,
}

/// Artifacts older than the current successful job, or at least a week old.
pub fn prunable_artifacts(
    artifacts: &[CiArtifact],
    current_success_at: Option<f64>,
    now: f64,
) -> Vec<String> {
    artifacts
        .iter()
        .filter(|a| {
            current_success_at.is_some_and(|success| a.created_at < success)
                || now - a.created_at >= ARTIFACT_MAX_AGE_SECS
        })
        .map(|a| a.id.clone())
        .collect()
}

fn actor() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "integrator".to_string(),
    }
}

fn ci_status(label: &str) -> CiStatus {
    match label.to_ascii_uppercase().as_str() {
        "PASSED" => CiStatus::Passed,
        "FAILED" => CiStatus::Failed,
        "RUNNING" => CiStatus::Running,
        "MANUAL" => CiStatus::Manual,
        "CANCELED" => CiStatus::Canceled,
        _ => CiStatus::Pending,
    }
}

pub(crate) fn staging_gate(label: &str) -> StagingGate {
    match label.to_ascii_uppercase().as_str() {
        "PASSED" | "OK" => StagingGate::Passed,
        "NOT_CONFIGURED" => StagingGate::NotConfigured,
        "FAILED" => StagingGate::Failed,
        "TIMEOUT" => StagingGate::Timeout,
        _ => StagingGate::Pending,
    }
}

pub struct Integrator<D: FoundryDb> {
    repo: Repo<D>,
    config: IntegratorConfig,
    reboot: RebootRunner,
}

impl<D: FoundryDb> Integrator<D> {
    pub fn new(repo: Repo<D>, config: IntegratorConfig) -> Self {
        let reboot = system_reboot_runner(config.reboot_timeout);
        Self {
            repo,
            config,
            reboot,
        }
    }

    pub fn with_reboot_runner(mut self, reboot: RebootRunner) -> Self {
        self.reboot = reboot;
        self
    }

    async fn pull(&self, id: &str) -> Result<PullRequestRecord, IntegratorError> {
        self.repo
            .get::<PullRequestRecord>(id)
            .await
            .map_err(storage)?
            .ok_or_else(|| IntegratorError::NotFound(id.to_string()))
    }

    async fn open_pull(&self, id: &str) -> Result<PullRequestRecord, IntegratorError> {
        let pull = self.pull(id).await?;
        if pull.state != PrState::Open {
            return Err(IntegratorError::NotOpen);
        }
        Ok(pull)
    }

    async fn task_of(
        &self,
        pull: &PullRequestRecord,
    ) -> Result<Option<TaskRecord>, IntegratorError> {
        match &pull.task {
            Some(id) => self.repo.get(id).await.map_err(storage),
            None => Ok(None),
        }
    }

    async fn audited(
        &self,
        action: &str,
        pull: &PullRequestRecord,
    ) -> Result<usize, IntegratorError> {
        let all: Vec<AuditRecord> = self.repo.list().await.map_err(storage)?;
        Ok(all
            .iter()
            .filter(|a| {
                a.action == action
                    && a.subject == pull.id
                    && a.details["head_sha"].as_str() == Some(pull.head_sha.as_str())
            })
            .count())
    }

    async fn note(
        &self,
        action: &str,
        pull: &PullRequestRecord,
        mut details: Value,
    ) -> Result<(), IntegratorError> {
        details["head_sha"] = json!(pull.head_sha);
        self.repo
            .audit(actor(), action, &pull.id, details)
            .await
            .map_err(storage)
    }

    async fn hand_to_orchestrator(
        &self,
        pull: &PullRequestRecord,
        task: Option<&TaskRecord>,
        payload: Value,
    ) -> Result<(), IntegratorError> {
        self.repo
            .send_message(AgentMessageRecord {
                id: String::new(),
                from_slot: None,
                to_slot: ORCHESTRATOR_SLOT,
                sprint: task.and_then(|t| t.sprint.clone()),
                task: pull.task.clone(),
                kind: MessageKind::Handoff,
                payload,
                status: MessageStatus::Unread,
                created_at: self.repo.now(),
            })
            .await
            .map_err(storage)?;
        Ok(())
    }

    async fn set_task(
        &self,
        task: &Option<String>,
        status: TaskStatus,
    ) -> Result<(), IntegratorError> {
        if let Some(id) = task {
            self.repo
                .update::<TaskRecord>(id, |t| t.status = status)
                .await
                .map_err(storage)?;
        }
        Ok(())
    }

    /// Messages that summon the integrator, oldest first. They are acknowledged
    /// as they are returned; other kinds stay unread.
    pub async fn drain_work(&self, slot: u32) -> Result<Vec<Work>, IntegratorError> {
        let mut work = Vec::new();
        for message in self.repo.unread_messages(slot).await.map_err(storage)? {
            if !matches!(
                message.kind,
                MessageKind::Summon | MessageKind::Delivery | MessageKind::PrReady
            ) {
                continue;
            }
            self.repo
                .ack_message(&message.id, slot)
                .await
                .map_err(storage)?;
            work.push(Work {
                message_id: message.id,
                kind: message.kind,
                task: message.task,
                payload: message.payload,
            });
        }
        Ok(work)
    }

    /// Records one review of `reviewed_sha`, refusing it if the request has moved
    /// on, so a review never approves a commit it did not see. Clear findings go back to a worker;
    /// a vague finding, or one with several valid fixes, becomes a question and
    /// pauses the task until the user picks.
    pub async fn review_round(
        &self,
        pr_id: &str,
        reviewed_sha: &str,
        findings: Vec<ReviewFinding>,
    ) -> Result<ReviewOutcome, IntegratorError> {
        let pull = self.open_pull(pr_id).await?;
        let task = self.task_of(&pull).await?;
        let (ask, clear): (Vec<&ReviewFinding>, Vec<&ReviewFinding>) =
            findings.iter().partition(|f| f.needs_user());
        let status = if !ask.is_empty() {
            "BLOCKED_USER"
        } else if !clear.is_empty() {
            "CHANGES_REQUESTED"
        } else {
            "APPROVED"
        };
        let open = findings.len() as u32;
        // The head check and the verdict are one write: a push cannot land between.
        let recorded = self
            .repo
            .update::<PullRequestRecord>(pr_id, |p| {
                if p.head_sha == reviewed_sha {
                    p.review_rounds += 1;
                    p.open_review_issues = Some(open);
                    p.review_status = status.to_string();
                }
            })
            .await
            .map_err(storage)?;
        if recorded.is_none_or(|p| p.head_sha != reviewed_sha) {
            return Err(IntegratorError::HeadMoved);
        }

        let mut question_ids = Vec::new();
        for finding in &ask {
            let id = uuid::Uuid::new_v4().to_string();
            self.repo
                .put(QuestionRecord {
                    severity: None,
                    id: id.clone(),
                    sprint: task.as_ref().and_then(|t| t.sprint.clone()),
                    task: pull.task.clone(),
                    kind: QuestionKind::ReviewAmbiguity,
                    prompt: format!(
                        "Review of {}, finding {}: {}",
                        pull.id, finding.id, finding.text
                    ),
                    options: numbered(&finding.remediations),
                    answer: None,
                    kb_checked_paths: Vec::new(),
                    kb_vagueness_reason: None,
                    status: QuestionStatus::Pending,
                    actor: actor(),
                    progress_pct: 0,
                    resolved_at: None,
                    repo_id: None,
                    room_id: None,
                    priority: None,
                })
                .await
                .map_err(storage)?;
            question_ids.push(id);
        }

        if !clear.is_empty() {
            let items: Vec<Value> = clear
                .iter()
                .map(|f| json!({"id": f.id, "text": f.text, "fix": f.remediations.first()}))
                .collect();
            self.hand_to_orchestrator(
                &pull,
                task.as_ref(),
                json!({"reason": "review_findings", "pr": pull.id, "head_sha": pull.head_sha, "findings": items}),
            )
            .await?;
        }

        if !ask.is_empty() {
            self.set_task(&pull.task, TaskStatus::BlockedUser).await?;
        } else if !clear.is_empty() {
            self.set_task(&pull.task, TaskStatus::Queued).await?;
        }
        if let Some(id) = &pull.task {
            self.repo
                .update::<TaskRecord>(id, |t| t.review_rounds += 1)
                .await
                .map_err(storage)?;
        }
        self.note(
            REVIEW_ROUND,
            &pull,
            json!({"findings": findings.len(), "questions": question_ids.len()}),
        )
        .await?;

        let clear_ids: Vec<String> = clear.iter().map(|f| f.id.clone()).collect();
        Ok(if findings.is_empty() {
            ReviewOutcome::Approved
        } else if question_ids.is_empty() {
            ReviewOutcome::Remediate {
                findings: clear_ids,
            }
        } else {
            ReviewOutcome::NeedsUser {
                question_ids,
                remediate: clear_ids,
            }
        })
    }

    /// What the merge gate sees now. A review that has not finished for this head,
    /// or a question still waiting for the user, counts as an open issue.
    pub async fn merge_evidence(&self, pr_id: &str) -> Result<MergeGateEvidence, IntegratorError> {
        let pull = self.open_pull(pr_id).await?;
        let waiting = self
            .repo
            .list::<QuestionRecord>()
            .await
            .map_err(storage)?
            .iter()
            .filter(|q| {
                q.kind == QuestionKind::ReviewAmbiguity
                    && q.status == QuestionStatus::Pending
                    && q.task == pull.task
                    && pull.task.is_some()
            })
            .count() as u32;
        let blocked = u32::from(waiting == 0 && pull.review_status == "BLOCKED_USER");
        Ok(MergeGateEvidence {
            provider: match pull.provider {
                VcsProvider::Github => ItemProvider::GitHub,
                VcsProvider::Gitlab => ItemProvider::GitLab,
            },
            pr_number: pull.pr_number,
            head_sha: pull.head_sha.clone(),
            review_rounds: pull.review_rounds,
            open_review_issues: pull
                .open_review_issues
                .unwrap_or(u32::MAX)
                .saturating_add(waiting)
                .saturating_add(blocked),
            ci_status: ci_status(&pull.ci_status),
            staging_status: staging_gate(&pull.staging_status),
        })
    }

    /// Merges the request through `gated_merge`, bound to its reviewed head. Only
    /// the user's `/merge` calls it: no loop merges on its own.
    pub async fn merge_for_user(
        &self,
        pr_id: &str,
        target: &MergeTarget<'_>,
        runner: &CliRunner,
    ) -> Result<MergeReceipt, IntegratorError> {
        let evidence = self.merge_evidence(pr_id).await?;
        let receipt =
            gated_merge::execute_auto_merge(&self.repo, target, &evidence, runner).await?;
        let pull = self.pull(pr_id).await?;
        self.repo
            .update::<PullRequestRecord>(pr_id, |p| p.state = PrState::Merged)
            .await
            .map_err(storage)?;
        self.set_task(&pull.task, TaskStatus::Merged).await?;
        Ok(receipt)
    }

    /// Decides what to do about the latest CI run of the current head.
    pub async fn watch_ci(
        &self,
        pr_id: &str,
        run: &CiRunItem,
        duration: Option<Duration>,
    ) -> Result<CiDecision, IntegratorError> {
        let pull = self.open_pull(pr_id).await?;
        if run.head_sha.as_deref() != Some(pull.head_sha.as_str()) {
            return Ok(CiDecision::Wait);
        }
        match run.status {
            CiStatus::Passed => Ok(CiDecision::Green),
            CiStatus::Pending | CiStatus::Running | CiStatus::Manual | CiStatus::Canceled => {
                Ok(CiDecision::Wait)
            }
            CiStatus::Failed => self.failed(&pull, run, duration).await,
        }
    }

    async fn failed(
        &self,
        pull: &PullRequestRecord,
        run: &CiRunItem,
        duration: Option<Duration>,
    ) -> Result<CiDecision, IntegratorError> {
        if duration.is_some_and(|d| check_job_duration(d).is_err()) {
            if self.audited(JOB_OVER_CAP, pull).await? > 0 {
                return Ok(CiDecision::Wait);
            }
            let task = self.task_of(pull).await?;
            self.note(JOB_OVER_CAP, pull, json!({"run": run.external_run_id}))
                .await?;
            self.hand_to_orchestrator(
                pull,
                task.as_ref(),
                json!({"reason": "job_over_cap", "pr": pull.id, "run": run.external_run_id}),
            )
            .await?;
            return Ok(CiDecision::SplitJob);
        }
        match run.failure {
            Some(CiFailureKind::CodeDefect) => self.remediate(pull, run).await,
            Some(CiFailureKind::RunnerInfra) => self.runner_issue(pull).await,
            _ => {
                self.pause(
                    pull,
                    "CI failed for a reason that is neither clearly your code nor the runner. Check the run, then choose.",
                )
                .await
            }
        }
    }

    async fn remediate(
        &self,
        pull: &PullRequestRecord,
        run: &CiRunItem,
    ) -> Result<CiDecision, IntegratorError> {
        if self.audited(CI_REMEDIATION, pull).await? > 0 {
            return Ok(CiDecision::Wait);
        }
        let Some(task) = self.task_of(pull).await? else {
            return self
                .pause(
                    pull,
                    "CI failed on code with no task to fix it. Check the run, then choose.",
                )
                .await;
        };
        self.note(CI_REMEDIATION, pull, json!({"run": run.external_run_id}))
            .await?;
        let retries = task.retry_count + 1;
        let breaker = retries >= MAX_RETRIES;
        self.repo
            .update::<TaskRecord>(&task.id, |t| {
                t.retry_count = retries;
                t.status = if breaker {
                    TaskStatus::BlockedUser
                } else {
                    TaskStatus::Queued
                };
            })
            .await
            .map_err(storage)?;
        if breaker {
            self.repo
                .audit(
                    actor(),
                    "orchestrator.circuit_breaker",
                    &task.id,
                    json!({"retry_count": retries, "sprint": task.sprint, "source": "ci"}),
                )
                .await
                .map_err(storage)?;
            return Ok(CiDecision::CircuitBreaker);
        }
        self.hand_to_orchestrator(
            pull,
            Some(&task),
            json!({"reason": "ci_failure", "pr": pull.id, "head_sha": pull.head_sha, "run": run.external_run_id}),
        )
        .await?;
        Ok(CiDecision::Remediate)
    }

    /// A frozen or broken runner is rebooted once per head commit when a command
    /// is configured and works; after that the user is asked.
    async fn runner_issue(&self, pull: &PullRequestRecord) -> Result<CiDecision, IntegratorError> {
        let argv = self.config.runner_reboot_cmd.clone();
        if let Some(argv) = argv
            && self.audited(RUNNER_REBOOT, pull).await? == 0
        {
            let reboot = self.reboot.clone();
            let command = argv.clone();
            let succeeded = tokio::task::spawn_blocking(move || reboot(&command))
                .await
                .is_ok_and(|result| result.is_ok_and(|run| run.code == 0));
            self.note(
                RUNNER_REBOOT,
                pull,
                json!({"argv0": argv[0], "succeeded": succeeded}),
            )
            .await?;
            if succeeded {
                return Ok(CiDecision::Rebooted);
            }
        }
        self.pause(
            pull,
            "The CI runner looks frozen or broken. Please reboot it manually, then choose.",
        )
        .await
    }

    async fn pause(
        &self,
        pull: &PullRequestRecord,
        text: &str,
    ) -> Result<CiDecision, IntegratorError> {
        let marker = format!(
            "[{} @ {}]",
            pull.id,
            pull.head_sha.get(..7).unwrap_or(&pull.head_sha)
        );
        let existing = self
            .repo
            .list::<QuestionRecord>()
            .await
            .map_err(storage)?
            .into_iter()
            .find(|q| {
                q.kind == QuestionKind::CiRunnerIssue
                    && q.status == QuestionStatus::Pending
                    && q.prompt.starts_with(&marker)
            });
        if let Some(question) = existing {
            return Ok(CiDecision::Paused {
                question: question.id,
            });
        }
        let task = self.task_of(pull).await?;
        let id = uuid::Uuid::new_v4().to_string();
        self.repo
            .put(QuestionRecord {
                severity: None,
                id: id.clone(),
                sprint: task.and_then(|t| t.sprint),
                task: pull.task.clone(),
                kind: QuestionKind::CiRunnerIssue,
                prompt: format!("{marker} {text}"),
                options: vec![
                    "1. I fixed it, run CI again".to_string(),
                    "2. Leave it paused".to_string(),
                ],
                answer: None,
                kb_checked_paths: Vec::new(),
                kb_vagueness_reason: None,
                status: QuestionStatus::Pending,
                actor: actor(),
                progress_pct: 0,
                resolved_at: None,
                repo_id: None,
                room_id: None,
                priority: None,
            })
            .await
            .map_err(storage)?;
        Ok(CiDecision::Paused { question: id })
    }
}

fn numbered(remediations: &[String]) -> Vec<String> {
    let mut paths: Vec<String> = remediations.to_vec();
    if paths.is_empty() {
        paths.push("Apply the reviewer's suggestion as written".to_string());
    }
    if paths.len() == 1 {
        paths.push("Leave it as it is".to_string());
    }
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| format!("{}. {path}", i + 1))
        .collect()
}
