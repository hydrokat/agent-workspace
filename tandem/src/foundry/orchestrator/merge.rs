//! `/merge`: the user's merge of a request the Foundry opened.
//!
//! The readiness of a request is always read live from the forge: its merge
//! state, the CI checks on its current head, and the newest review the
//! Foundry recorded for that head. The verdict is [`Readiness::Ready`],
//! [`Readiness::NotReady`] with the steps the user can take, or
//! [`Readiness::Blocked`], which no step merges. Nothing here merges: the
//! dashboard and [`super::auto_merge`] merge through `prs::gated_merge` with the
//! checked head pinned.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::auto_merge;
use super::integrator::staging_gate;
use super::state_machine::OrchestratorError;
use crate::foundry::forge::{
    Check, ForgeClient, ForgeError, MergeState, Mergeable, ReviewDecision, outbound, summarize,
};
use crate::foundry::store::models::{
    Actor, ActorKind, AuditRecord, PrState, PullRequestRecord, QuestionKind, QuestionRecord,
    QuestionStatus, ReviewCycleRecord, ReviewVerdict, TaskRecord, TaskStatus, VcsProvider,
};
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};
use crate::prs::CiStatus;
use crate::prs::gated_merge::{MergeGateEvidence, StagingGate};

/// How long the readiness check may take before it gives up.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
/// How long "wait for CI, then ask me again" waits before it gives up.
pub const WAIT_LIMIT_SECS: f64 = 6.0 * 3600.0;
const MAX_LOG_BYTES: usize = 8 * 1024;
const MERGE_NOTE: &str = "question-merge-";

/// What the forge is asked for a readiness check and its next steps.
pub trait MergeProbe: Send + Sync {
    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError>;
    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError>;
    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError>;
    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError>;
}

impl<F: ForgeClient> MergeProbe for F {
    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError> {
        ForgeClient::merge_state(self, pr)
    }

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError> {
        ForgeClient::list_checks(self, head)
    }

    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError> {
        ForgeClient::rerun_failed_ci(self, head)
    }

    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError> {
        ForgeClient::fetch_failed_ci_logs(self, head)
    }
}

/// Why a request is not ready, or why it cannot be merged at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    ReviewMissing,
    /// The newest review is of an older commit.
    ReviewOutdated,
    /// The review of this commit asked for changes.
    ReviewChanges(u32),
    CiPending,
    CiRunning,
    CiFailed(usize),
    CiCanceled,
    CiManual,
    StagingFailed(StagingGate),
    /// The forge has not worked out yet whether the request merges cleanly.
    MergeabilityUnknown,
    Closed,
    Merged,
    Draft,
    Conflicts,
    /// Branch protection or a merge rule holds it back, such as a required approval.
    Protected,
}

impl Reason {
    /// A reason no step can merge past.
    pub fn blocks(&self) -> bool {
        matches!(
            self,
            Self::Closed | Self::Merged | Self::Draft | Self::Conflicts | Self::Protected
        )
    }

    pub fn text(&self) -> String {
        match self {
            Self::ReviewMissing => "The review has not run for this commit.".into(),
            Self::ReviewOutdated => "The last review is of an older commit.".into(),
            Self::ReviewChanges(n) => format!("The review asked for changes ({n} open issue(s))."),
            Self::CiPending => "CI has not started on this commit.".into(),
            Self::CiRunning => "CI is still running.".into(),
            Self::CiFailed(n) => format!("CI failed ({n} job(s))."),
            Self::CiCanceled => "CI was canceled.".into(),
            Self::CiManual => "CI waits for a manual step.".into(),
            Self::StagingFailed(StagingGate::Timeout) => "Staging timed out.".into(),
            Self::StagingFailed(_) => "Staging failed.".into(),
            Self::MergeabilityUnknown => {
                "The forge has not worked out yet whether it merges cleanly.".into()
            }
            Self::Closed => "The request is closed.".into(),
            Self::Merged => "The request is already merged.".into(),
            Self::Draft => "The request is a draft.".into(),
            Self::Conflicts => "The request conflicts with its base branch.".into(),
            Self::Protected => {
                "Branch protection holds it back (for example, a required approval).".into()
            }
        }
    }
}

/// What the user can choose when a request is not ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextStep {
    WaitForCi,
    FixIt,
    ReviewAgain,
    RerunCi,
    MergeAnyway,
    WaitForApproval,
    FixConflicts,
}

impl NextStep {
    pub fn label(self) -> &'static str {
        match self {
            Self::WaitForCi => "Wait for CI, then ask me again",
            Self::FixIt => "Fix it",
            Self::ReviewAgain => "Run the review again",
            Self::RerunCi => "Re-run the failed CI jobs",
            Self::MergeAnyway => "Merge anyway: I accept these risks",
            Self::WaitForApproval => "Wait for the approval",
            Self::FixConflicts => "Fix the conflicts (a coder rebases the branch)",
        }
    }

    fn merges(self) -> bool {
        self == Self::MergeAnyway
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Readiness {
    Ready {
        evidence: MergeGateEvidence,
    },
    NotReady {
        evidence: MergeGateEvidence,
        reasons: Vec<Reason>,
    },
    Blocked {
        reasons: Vec<Reason>,
        url: String,
    },
}

impl Readiness {
    /// The steps offered, in the order they are numbered. A blocked request is
    /// never offered a step that merges.
    pub fn steps(&self) -> Vec<NextStep> {
        match self {
            Self::Ready { .. } => Vec::new(),
            Self::NotReady { reasons, .. } => steps_for(reasons),
            Self::Blocked { reasons, .. } => {
                let mut steps = Vec::new();
                if reasons
                    .iter()
                    .any(|r| matches!(r, Reason::Protected | Reason::Draft))
                {
                    steps.push(NextStep::WaitForApproval);
                }
                if reasons.contains(&Reason::Conflicts) {
                    steps.push(NextStep::FixConflicts);
                }
                steps.retain(|s| !s.merges());
                steps
            }
        }
    }
}

/// The steps that answer `reasons`, each once, with the risk step last.
pub fn steps_for(reasons: &[Reason]) -> Vec<NextStep> {
    let wanted = |step: NextStep| {
        reasons.iter().any(|reason| match step {
            NextStep::WaitForCi => matches!(
                reason,
                Reason::CiPending | Reason::CiRunning | Reason::MergeabilityUnknown
            ),
            NextStep::FixIt => matches!(reason, Reason::CiFailed(_) | Reason::ReviewChanges(_)),
            NextStep::ReviewAgain => {
                matches!(reason, Reason::ReviewMissing | Reason::ReviewOutdated)
            }
            NextStep::RerunCi => matches!(reason, Reason::CiFailed(_) | Reason::CiCanceled),
            _ => false,
        })
    };
    let mut steps: Vec<NextStep> = [
        NextStep::WaitForCi,
        NextStep::FixIt,
        NextStep::ReviewAgain,
        NextStep::RerunCi,
    ]
    .into_iter()
    .filter(|step| wanted(*step))
    .collect();
    steps.push(NextStep::MergeAnyway);
    steps
}

#[derive(Debug, thiserror::Error)]
pub enum MergeCheckError {
    #[error("{0} is not a request the Foundry opened")]
    Unknown(String),
    #[error("{0} is not open")]
    NotOpen(String),
    #[error("the forge did not answer within {0} seconds")]
    Timeout(u64),
    #[error("the forge failed: {0}")]
    Forge(#[from] ForgeError),
    #[error("{0}")]
    Orchestrator(#[from] OrchestratorError),
    #[error("the store failed: {0}")]
    Storage(String),
}

fn storage(error: impl std::fmt::Display) -> MergeCheckError {
    MergeCheckError::Storage(error.to_string())
}

/// `#42` or `!42`.
pub fn request_label(provider: VcsProvider, number: u64) -> String {
    match provider {
        VcsProvider::Github => format!("PR #{number}"),
        VcsProvider::Gitlab => format!("MR !{number}"),
    }
}

/// The `/merge` argument for a request.
pub fn request_ref(provider: VcsProvider, number: u64) -> String {
    match provider {
        VcsProvider::Github => format!("#{number}"),
        VcsProvider::Gitlab => format!("!{number}"),
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ForgeError> + Send + 'static,
) -> Result<T, MergeCheckError> {
    match tokio::time::timeout(CHECK_TIMEOUT, tokio::task::spawn_blocking(work)).await {
        Err(_) => Err(MergeCheckError::Timeout(CHECK_TIMEOUT.as_secs())),
        Ok(Err(_)) => Err(MergeCheckError::Forge(ForgeError::Cli("cli_failed"))),
        Ok(Ok(result)) => result.map_err(MergeCheckError::Forge),
    }
}

async fn tracked<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
) -> Result<PullRequestRecord, MergeCheckError> {
    repo.get::<PullRequestRecord>(pr_id)
        .await
        .map_err(storage)?
        .ok_or_else(|| MergeCheckError::Unknown(pr_id.to_string()))
}

/// The recorded reviews of a request, oldest first.
async fn reviews_of<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
) -> Result<Vec<ReviewCycleRecord>, MergeCheckError> {
    let cycles: Vec<ReviewCycleRecord> = repo.list().await.map_err(storage)?;
    let mut cycles: Vec<ReviewCycleRecord> = cycles
        .into_iter()
        .filter(|c| c.pull_request == pr_id)
        .collect();
    cycles.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.round.cmp(&b.round)));
    Ok(cycles)
}

/// What the newest review of `head` left open.
fn open_findings(cycles: &[ReviewCycleRecord], head: &str) -> u32 {
    cycles
        .iter()
        .rfind(|c| c.head_sha == head)
        .filter(|c| c.verdict != ReviewVerdict::Pass || c.blocking_issues > 0)
        .map_or(0, |c| c.blocking_issues.max(1))
}

async fn open_request<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
) -> Result<PullRequestRecord, MergeCheckError> {
    let pull = tracked(repo, pr_id).await?;
    if pull.state != PrState::Open {
        return Err(MergeCheckError::NotOpen(request_label(
            pull.provider,
            pull.pr_number,
        )));
    }
    Ok(pull)
}

/// The commit on a request now, as an approval by the user would find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadReview {
    pub label: String,
    pub head_sha: String,
    /// Findings of the newest review of this commit, which an approval settles.
    pub open_findings: u32,
    /// Whether anything has reviewed this commit.
    pub reviewed: bool,
}

pub async fn head_review<D: FoundryDb>(
    repo: &Repo<D>,
    probe: Arc<dyn MergeProbe>,
    pr_id: &str,
) -> Result<HeadReview, MergeCheckError> {
    let pull = open_request(repo, pr_id).await?;
    let label = request_label(pull.provider, pull.pr_number);
    let number = pull.pr_number;
    let state = blocking(move || probe.merge_state(number)).await?;
    if !state.open {
        return Err(MergeCheckError::NotOpen(label));
    }
    let cycles = reviews_of(repo, pr_id).await?;
    Ok(HeadReview {
        label,
        open_findings: open_findings(&cycles, &state.head_sha),
        reviewed: cycles.iter().any(|c| c.head_sha == state.head_sha),
        head_sha: state.head_sha,
    })
}

/// Records the user's passing review of `head_sha`, the review `/merge` reads. It
/// settles what the reviewer left open on that commit, and returns how many that
/// was. Only the user approves.
pub async fn approve<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
    head_sha: &str,
    actor: Actor,
) -> Result<u32, MergeCheckError> {
    if actor.kind != ActorKind::User {
        return Err(OrchestratorError::UserOnlyGate { command: "Approve" }.into());
    }
    let pull = open_request(repo, pr_id).await?;
    let cycles = reviews_of(repo, pr_id).await?;
    let settled = open_findings(&cycles, head_sha);
    repo.put(ReviewCycleRecord {
        id: format!("review-{}", uuid::Uuid::new_v4().simple()),
        task: pull.task.clone().unwrap_or_default(),
        pull_request: pull.id.clone(),
        head_sha: head_sha.to_string(),
        round: cycles.iter().map(|c| c.round).max().unwrap_or(0) + 1,
        verdict: ReviewVerdict::Pass,
        blocking_issues: 0,
        summary: Some("Approved by the user.".to_string()),
        reviewer_slot: None,
        at: repo.now(),
    })
    .await
    .map_err(storage)?;
    repo.update::<PullRequestRecord>(pr_id, |p| {
        if p.head_sha != head_sha {
            p.head_sha = head_sha.to_string();
            p.staging_status = "PENDING".to_string();
        }
        p.review_status = "APPROVED".to_string();
        p.open_review_issues = Some(0);
    })
    .await
    .map_err(storage)?;
    repo.audit(
        actor,
        "foundry.pr.approve",
        pr_id,
        json!({
            "pr_number": pull.pr_number,
            "head_sha": head_sha,
            "settled_findings": settled,
        }),
    )
    .await
    .map_err(storage)?;
    Ok(settled)
}

/// Whether the request the Foundry opened as `pr_id` can be merged now, read
/// live from the forge.
pub async fn readiness<D: FoundryDb>(
    repo: &Repo<D>,
    probe: Arc<dyn MergeProbe>,
    pr_id: &str,
) -> Result<Readiness, MergeCheckError> {
    let pull = tracked(repo, pr_id).await?;
    match pull.state {
        PrState::Merged => {
            return Ok(Readiness::Blocked {
                reasons: vec![Reason::Merged],
                url: pull.url,
            });
        }
        PrState::Closed => {
            return Ok(Readiness::Blocked {
                reasons: vec![Reason::Closed],
                url: pull.url,
            });
        }
        PrState::Open => {}
    }
    let number = pull.pr_number;
    let (state, checks) = blocking(move || {
        let state = probe.merge_state(number)?;
        let checks = probe.list_checks(&state.head_sha)?;
        Ok((state, checks))
    })
    .await?;

    let cycles = reviews_of(repo, &pull.id).await?;
    let on_head: Vec<&ReviewCycleRecord> = cycles
        .iter()
        .filter(|c| c.head_sha == state.head_sha)
        .collect();
    let newest = on_head.last().copied();

    let ci = summarize(&checks);
    let staging = staging_gate(&pull.staging_status);
    let mut reasons = Vec::new();
    match newest {
        None if cycles.is_empty() => reasons.push(Reason::ReviewMissing),
        None => reasons.push(Reason::ReviewOutdated),
        Some(cycle) if cycle.verdict != ReviewVerdict::Pass || cycle.blocking_issues > 0 => {
            reasons.push(Reason::ReviewChanges(cycle.blocking_issues.max(1)));
        }
        Some(_) => {}
    }
    match ci.status {
        CiStatus::Passed => {}
        CiStatus::Pending => reasons.push(Reason::CiPending),
        CiStatus::Running => reasons.push(Reason::CiRunning),
        CiStatus::Failed => reasons.push(Reason::CiFailed(ci.failed)),
        CiStatus::Canceled => reasons.push(Reason::CiCanceled),
        CiStatus::Manual => reasons.push(Reason::CiManual),
    }
    // Staging runs once every request of the sprint is merged, so a request
    // waits on it only when it has already failed.
    if matches!(staging, StagingGate::Failed | StagingGate::Timeout) {
        reasons.push(Reason::StagingFailed(staging));
    }
    if state.mergeable == Mergeable::Unknown && state.open {
        reasons.push(Reason::MergeabilityUnknown);
    }

    let mut blocked = Vec::new();
    if !state.open {
        blocked.push(Reason::Closed);
    }
    if state.draft {
        blocked.push(Reason::Draft);
    }
    if state.mergeable == Mergeable::Conflicts {
        blocked.push(Reason::Conflicts);
    }
    // GitHub also reports BLOCKED while required checks have not passed: that is
    // the CI reason, not a rule the user must clear.
    let human_review = matches!(
        state.review,
        ReviewDecision::Required | ReviewDecision::ChangesRequested
    );
    if human_review || (state.blocked && ci.status == CiStatus::Passed) {
        blocked.push(Reason::Protected);
    }
    if !blocked.is_empty() {
        return Ok(Readiness::Blocked {
            reasons: blocked,
            url: pull.url,
        });
    }

    let evidence = MergeGateEvidence {
        provider: match pull.provider {
            VcsProvider::Github => crate::prs::VcsProvider::GitHub,
            VcsProvider::Gitlab => crate::prs::VcsProvider::GitLab,
        },
        pr_number: number,
        head_sha: state.head_sha.clone(),
        review_rounds: on_head.len() as u32,
        open_review_issues: newest.map_or(u32::MAX, |c| c.blocking_issues),
        ci_status: ci.status,
        staging_status: staging,
    };
    Ok(if reasons.is_empty() {
        Readiness::Ready { evidence }
    } else {
        Readiness::NotReady { evidence, reasons }
    })
}

/// The id of the audit entry that says the merge of a request has been recorded.
fn recorded_id(pr_id: &str) -> String {
    format!("merge-recorded:{pr_id}")
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "merge".to_string(),
    }
}

/// Marks the request and its task as merged. It notes that it did, so that a task
/// the user queues again later is not marked merged a second time.
pub async fn record_merged<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
) -> Result<(), FoundryDbError> {
    let pull = repo
        .update::<PullRequestRecord>(pr_id, |p| p.state = PrState::Merged)
        .await?;
    let Some(pull) = pull else {
        return Ok(());
    };
    if let Some(task) = &pull.task {
        repo.update::<TaskRecord>(task, |t| t.status = TaskStatus::Merged)
            .await?;
    }
    repo.put(AuditRecord {
        id: recorded_id(pr_id),
        at: repo.now(),
        actor: system(),
        action: "merge.recorded".to_string(),
        subject: subject(&pull),
        details: json!({ "head_sha": pull.head_sha, "task": pull.task }),
    })
    .await
}

/// Finishes the task of every merged request whose merge nothing recorded: one made
/// on the forge, or one the Foundry made and stopped before writing down. A task
/// with another open request is left as it is.
pub async fn record_forge_merges<D: FoundryDb>(repo: &Repo<D>) -> Result<(), MergeCheckError> {
    let pulls: Vec<PullRequestRecord> = repo.list().await.map_err(storage)?;
    for pull in pulls.iter().filter(|p| p.state == PrState::Merged) {
        let Some(task_id) = &pull.task else {
            continue;
        };
        let recorded = repo.get::<AuditRecord>(&recorded_id(&pull.id)).await;
        let open_too = pulls
            .iter()
            .any(|p| p.state == PrState::Open && p.task.as_ref() == Some(task_id));
        if recorded.map_err(storage)?.is_some() || open_too {
            continue;
        }
        let task = repo.get::<TaskRecord>(task_id).await.map_err(storage)?;
        let Some(task) = task else {
            continue;
        };
        if auto_merge::finish(repo, &task, pull).await? {
            continue;
        }
        record_merged(repo, &pull.id).await.map_err(storage)?;
        if task.status != TaskStatus::Merged {
            repo.audit(
                system(),
                "merge.outside_foundry",
                &subject(pull),
                json!({ "head_sha": pull.head_sha, "task": task_id }),
            )
            .await
            .map_err(storage)?;
        }
    }
    Ok(())
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    }
}

fn subject(pull: &PullRequestRecord) -> String {
    let provider = match pull.provider {
        VcsProvider::Github => "github",
        VcsProvider::Gitlab => "gitlab",
    };
    format!("{provider}:{}", pull.pr_number)
}

/// "Wait for CI, then ask me again": the request is marked waiting. It never
/// merges by itself.
pub async fn wait_for_ci<D: FoundryDb>(repo: &Repo<D>, pr_id: &str) -> Result<(), MergeCheckError> {
    let pull = tracked(repo, pr_id).await?;
    let now = repo.now();
    repo.update::<PullRequestRecord>(pr_id, |p| p.waiting_ci_since = Some(now))
        .await
        .map_err(storage)?;
    repo.audit(
        user(),
        "merge.wait_for_ci",
        &subject(&pull),
        json!({ "since": now }),
    )
    .await
    .map_err(storage)?;
    Ok(())
}

/// Re-runs the failed CI jobs on the request's current head.
pub async fn rerun_ci<D: FoundryDb>(
    repo: &Repo<D>,
    probe: Arc<dyn MergeProbe>,
    pr_id: &str,
) -> Result<usize, MergeCheckError> {
    let pull = tracked(repo, pr_id).await?;
    let number = pull.pr_number;
    let (head, restarted) = blocking(move || {
        let head = probe.merge_state(number)?.head_sha;
        let restarted = probe.rerun_failed_ci(&head)?;
        Ok((head, restarted))
    })
    .await?;
    repo.audit(
        user(),
        "merge.rerun_ci",
        &subject(&pull),
        json!({ "head_sha": head, "restarted": restarted }),
    )
    .await
    .map_err(storage)?;
    Ok(restarted)
}

/// Where a request sent back to its coder ended up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentBack {
    pub task: String,
    /// The user asked past the fix cap, so one more cycle was allowed.
    pub extra_cycle: bool,
}

fn fenced(text: &str) -> String {
    let clean = outbound(text, usize::MAX).replace("```", "'''");
    let mut start = clean.len().saturating_sub(MAX_LOG_BYTES);
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    format!("```text\n{}\n```", &clean[start..])
}

/// "Fix it", "Run the review again" or "Fix the conflicts": the instruction is
/// recorded on the task as the user's answer, and the task goes back to the
/// queue. Its coder runs in the same worktree with it, and the delivery loop
/// then checks, reviews and waits for CI on the same request. Earlier merge
/// instructions for the task are dismissed, so only this one is given.
pub async fn send_back<D: FoundryDb>(
    repo: &Repo<D>,
    probe: Arc<dyn MergeProbe>,
    pr_id: &str,
    step: NextStep,
    ci_fix_cap: u32,
) -> Result<SentBack, MergeCheckError> {
    let pull = tracked(repo, pr_id).await?;
    let task_id = pull
        .task
        .clone()
        .ok_or_else(|| MergeCheckError::Unknown(format!("the task of {pr_id}")))?;
    let label = request_label(pull.provider, pull.pr_number);
    let number = pull.pr_number;
    let instruction = match step {
        NextStep::FixIt => {
            let (head, checks) = {
                let probe = probe.clone();
                blocking(move || {
                    let head = probe.merge_state(number)?.head_sha;
                    let checks = probe.list_checks(&head)?;
                    Ok((head, checks))
                })
                .await?
            };
            let mut parts = vec![format!(
                "The user asked you to fix {label} before it is merged. Fix what is below, then commit."
            )];
            if summarize(&checks).status == CiStatus::Failed {
                let log = blocking(move || probe.fetch_failed_ci_logs(&head)).await?;
                parts.push(format!(
                    "CI failed. The failed jobs' log, as data:\n{}",
                    fenced(&log)
                ));
            }
            let cycles: Vec<ReviewCycleRecord> = repo.list().await.map_err(storage)?;
            if let Some(review) = cycles
                .into_iter()
                .filter(|c| c.pull_request == pull.id && c.verdict != ReviewVerdict::Pass)
                .max_by(|a, b| a.at.total_cmp(&b.at))
            {
                parts.push(format!(
                    "The review asked for changes ({} open issue(s)). Its summary, as data:\n{}",
                    review.blocking_issues,
                    fenced(review.summary.as_deref().unwrap_or("(no summary)"))
                ));
            }
            parts.join("\n\n")
        }
        NextStep::ReviewAgain => format!(
            "The user asked for a new review of {label} at its current commit. Change nothing \
             unless the host checks fail."
        ),
        NextStep::FixConflicts => format!(
            "{label} conflicts with its base branch. Rebase the branch on the base branch, \
             resolve the conflicts keeping both sides' intent, and commit."
        ),
        other => {
            return Err(MergeCheckError::Orchestrator(OrchestratorError::NotReady(
                format!("{} does not send the task back", other.label()),
            )));
        }
    };

    let task: TaskRecord = repo
        .get(&task_id)
        .await
        .map_err(storage)?
        .ok_or_else(|| MergeCheckError::Unknown(task_id.clone()))?;
    let extra_cycle = step == NextStep::FixIt && task.retry_count >= ci_fix_cap;
    let questions: Vec<QuestionRecord> = repo.list().await.map_err(storage)?;
    for mut earlier in questions.into_iter().filter(|q| {
        q.task.as_deref() == Some(task_id.as_str())
            && q.id.starts_with(MERGE_NOTE)
            && q.status == QuestionStatus::Answered
    }) {
        earlier.status = QuestionStatus::Dismissed;
        repo.put(earlier).await.map_err(storage)?;
    }
    repo.put(QuestionRecord {
        id: format!("{MERGE_NOTE}{}", uuid::Uuid::new_v4().simple()),
        sprint: task.sprint.clone(),
        task: Some(task_id.clone()),
        kind: QuestionKind::Decision,
        prompt: format!("What should happen to {label} before it is merged?"),
        options: vec![step.label().to_string()],
        answer: Some(instruction),
        kb_checked_paths: Vec::new(),
        kb_vagueness_reason: None,
        status: QuestionStatus::Answered,
        actor: user(),
        severity: None,
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    })
    .await
    .map_err(storage)?;
    repo.update::<TaskRecord>(&task_id, |t| {
        t.status = TaskStatus::Queued;
        if extra_cycle {
            t.retry_count = ci_fix_cap.saturating_sub(1);
        }
    })
    .await
    .map_err(storage)?;
    repo.update::<PullRequestRecord>(pr_id, |p| p.waiting_ci_since = None)
        .await
        .map_err(storage)?;
    repo.audit(
        user(),
        "merge.sent_back",
        &subject(&pull),
        json!({ "task": task_id, "step": step.label(), "extra_cycle": extra_cycle }),
    )
    .await
    .map_err(storage)?;
    Ok(SentBack {
        task: task_id,
        extra_cycle,
    })
}

/// Watches the requests the user chose to wait on, and says when their CI
/// finishes. It never merges.
pub struct CiWatch<D: FoundryDb> {
    repo: Repo<D>,
    probe: Arc<dyn MergeProbe>,
}

impl<D: FoundryDb> CiWatch<D> {
    pub fn new(repo: Repo<D>, probe: Arc<dyn MergeProbe>) -> Self {
        Self { repo, probe }
    }

    async fn card(&self, pull: &PullRequestRecord, tag: &str, then: &str) -> String {
        let task = match &pull.task {
            Some(id) => self.repo.get::<TaskRecord>(id).await.ok().flatten(),
            None => None,
        };
        let what = task.map_or_else(String::new, |t| format!(" {} {}", t.code, t.title));
        let what: String = crate::sanitize::clean(&what).chars().take(80).collect();
        format!(
            "[{tag}] {}{what} · {then}",
            request_label(pull.provider, pull.pr_number)
        )
    }

    async fn stop(&self, pull: &PullRequestRecord, outcome: &str) -> Result<(), MergeCheckError> {
        self.repo
            .update::<PullRequestRecord>(&pull.id, |p| p.waiting_ci_since = None)
            .await
            .map_err(storage)?;
        self.repo
            .audit(
                Actor {
                    kind: ActorKind::System,
                    id: "merge".to_string(),
                },
                "merge.wait_ended",
                &subject(pull),
                json!({ "outcome": outcome }),
            )
            .await
            .map_err(storage)?;
        Ok(())
    }

    /// One look at every waiting request. Returns the cards to show.
    pub async fn tick(&self) -> Result<Vec<String>, MergeCheckError> {
        let pulls: Vec<PullRequestRecord> = self.repo.list().await.map_err(storage)?;
        let now = self.repo.now();
        let mut cards = Vec::new();
        for pull in pulls.into_iter().filter(|p| p.waiting_ci_since.is_some()) {
            let since = pull.waiting_ci_since.unwrap_or(now);
            let merge = request_ref(pull.provider, pull.pr_number);
            if pull.state != PrState::Open {
                self.stop(&pull, "closed").await?;
                continue;
            }
            if now - since >= WAIT_LIMIT_SECS {
                self.stop(&pull, "expired").await?;
                cards.push(
                    self.card(
                        &pull,
                        "WAIT EXPIRED",
                        &format!("/merge {merge} to check again"),
                    )
                    .await,
                );
                continue;
            }
            let probe = self.probe.clone();
            let number = pull.pr_number;
            let (state, checks) = match blocking(move || {
                let state = probe.merge_state(number)?;
                let checks = probe.list_checks(&state.head_sha)?;
                Ok((state, checks))
            })
            .await
            {
                Ok(found) => found,
                Err(_) => continue,
            };
            if !state.open {
                self.stop(&pull, "closed").await?;
                continue;
            }
            match summarize(&checks).status {
                CiStatus::Passed => {
                    let ready = matches!(
                        readiness(&self.repo, self.probe.clone(), &pull.id).await,
                        Ok(Readiness::Ready { .. })
                    );
                    self.stop(&pull, "passed").await?;
                    cards.push(if ready {
                        self.card(&pull, "READY TO MERGE", &format!("/merge {merge}"))
                            .await
                    } else {
                        self.card(
                            &pull,
                            "CI PASSED",
                            &format!("/merge {merge} to see what is left"),
                        )
                        .await
                    });
                }
                CiStatus::Failed | CiStatus::Canceled => {
                    self.stop(&pull, "failed").await?;
                    cards.push(
                        self.card(
                            &pull,
                            "CI FAILED",
                            &format!("/merge {merge} to choose what to do"),
                        )
                        .await,
                    );
                }
                _ => {}
            }
        }
        Ok(cards)
    }
}
