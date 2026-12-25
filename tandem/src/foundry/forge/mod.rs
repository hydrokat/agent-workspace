//! Pull and merge request forges (GitHub, GitLab) as the Foundry sees them.
//!
//! [`ForgeClient`] is what the delivery loop calls: push a `foundry/…` branch,
//! open a request, fetch its head for review, post a review, read and re-run CI,
//! read whether it can merge, merge it through `prs::gated_merge`, and read a
//! deploy workflow. [`gh::GhCli`], [`glab::GlabCli`] and [`mock::MockForge`]
//! implement it and pass one contract suite (`tests/test_foundry_forge.rs`).
//!
//! Text the Foundry sends (titles, bodies, reviews) and the CI logs it reads are
//! redacted and capped here. Callers go through [`AuditedForge`], which writes an
//! audit record before each call.

pub mod gh;
pub mod glab;
pub mod mock;

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::config::{FactoryConfig, Forge};
use super::git::refs::is_foundry_branch;
use super::git::worktrees::GitRunner;
use crate::factory::broker::git::AllowedGitSubcommand;
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::Actor;
use crate::foundry::store::repo::Repo;
use crate::prs::gated_merge::{MergeError, MergeGateEvidence, MergeReceipt};
use crate::prs::gh::is_commit_sha;
use crate::prs::remote::Remote;
use crate::prs::{CiFailureKind, CiStatus, VcsProvider};

/// The most text the Foundry posts in one title, body or review.
pub const MAX_POST_BYTES: usize = 64 * 1024;
/// The most failed-CI log text handed to an agent.
pub const MAX_LOG_BYTES: usize = 256 * 1024;
const MAX_TITLE_CHARS: usize = 256;
const MAX_WORKFLOW_LEN: usize = 100;

/// Every message is fixed text: nothing from a CLI's output is kept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ForgeError {
    #[error("invalid forge input: {0}")]
    InvalidInput(&'static str),
    #[error("the CLI failed: {0}")]
    Cli(&'static str),
    #[error("git failed: {0}")]
    Git(String),
    #[error("the head commit changed since it was reviewed")]
    HeadMoved,
    #[error(transparent)]
    Merge(MergeError),
    #[error("the audit log could not be written: {0}")]
    Audit(String),
    #[error("{0} was not found")]
    NotFound(String),
}

impl From<MergeError> for ForgeError {
    fn from(error: MergeError) -> Self {
        match error {
            MergeError::ShaMismatch => Self::HeadMoved,
            other => Self::Merge(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePrRequest {
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInfo {
    pub number: u64,
    pub url: String,
    pub head_sha: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewVerdict {
    pub fn heading(self) -> &'static str {
        match self {
            Self::Approve => "Foundry review: approved",
            Self::RequestChanges => "Foundry review: changes requested",
            Self::Comment => "Foundry review",
        }
    }
}

/// A review is posted as a comment headed by its verdict: a forge refuses an
/// approval or a change request from the request's own author, which is the
/// user whose CLI login the Foundry uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPayload {
    pub verdict: ReviewVerdict,
    pub body: String,
}

/// One CI check (GitHub job) or GitLab job on a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    /// The GitHub workflow run, or the GitLab pipeline, the job belongs to.
    pub run_id: String,
    pub name: String,
    /// The GitHub workflow, or the GitLab stage.
    pub workflow: String,
    pub status: CiStatus,
    pub conclusion: Option<String>,
    pub failure: Option<CiFailureKind>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiSummary {
    pub status: CiStatus,
    pub failure: Option<CiFailureKind>,
    pub total: usize,
    pub failed: usize,
}

/// One status for a commit's checks: a failure wins, then anything still
/// running, then a cancellation. No checks at all reads as pending.
pub fn summarize(checks: &[Check]) -> CiSummary {
    let has = |status: CiStatus| checks.iter().any(|c| c.status == status);
    let failed: Vec<&Check> = checks
        .iter()
        .filter(|c| c.status == CiStatus::Failed)
        .collect();
    let status = if !failed.is_empty() {
        CiStatus::Failed
    } else if checks.is_empty() || has(CiStatus::Pending) {
        CiStatus::Pending
    } else if has(CiStatus::Running) {
        CiStatus::Running
    } else if has(CiStatus::Manual) {
        CiStatus::Manual
    } else if has(CiStatus::Canceled) {
        CiStatus::Canceled
    } else {
        CiStatus::Passed
    };
    let failure = [
        CiFailureKind::CodeDefect,
        CiFailureKind::AuthOrQuota,
        CiFailureKind::RunnerInfra,
    ]
    .into_iter()
    .find(|kind| failed.iter().any(|c| c.failure == Some(*kind)))
    .or_else(|| (!failed.is_empty()).then_some(CiFailureKind::Unknown));
    CiSummary {
        status,
        failure,
        total: checks.len(),
        failed: failed.len(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    Yes,
    Conflicts,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    Required,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeState {
    pub open: bool,
    pub draft: bool,
    pub mergeable: Mergeable,
    /// Branch protection or a merge rule holds it back.
    pub blocked: bool,
    pub review: ReviewDecision,
    pub head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployRun {
    pub id: String,
    pub status: CiStatus,
    pub head_sha: Option<String>,
    pub url: String,
}

pub trait ForgeClient: Send + Sync + 'static {
    fn provider(&self) -> VcsProvider;

    /// Pushes `HEAD` of `worktree` to `origin` as `refs/heads/<branch>`, never forced.
    fn push_branch(&self, worktree: &Path, branch: &str) -> Result<(), ForgeError>;

    fn create_pr(&self, request: &CreatePrRequest) -> Result<PrInfo, ForgeError>;

    /// Fetches the request's head into the repository and returns its commit.
    fn fetch_pr_ref(&self, pr: u64) -> Result<String, ForgeError>;

    fn post_review(&self, pr: u64, review: &ReviewPayload) -> Result<(), ForgeError>;

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError>;

    fn poll_ci(&self, head: &str) -> Result<CiSummary, ForgeError> {
        Ok(summarize(&self.list_checks(head)?))
    }

    /// The failed jobs' logs on `head`, redacted and capped at [`MAX_LOG_BYTES`].
    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError>;

    /// Re-runs the failed jobs on `head`; returns how many runs or pipelines were restarted.
    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError>;

    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError>;

    /// Merges through `prs::gated_merge` only, bound to `evidence.head_sha`. A
    /// refusal, branch protection included, is returned as it is.
    fn merge_pr<D: FoundryDb>(
        &self,
        repo: &Repo<D>,
        evidence: &MergeGateEvidence,
    ) -> impl Future<Output = Result<MergeReceipt, ForgeError>> + Send;

    /// The latest run of the named deploy workflow on `branch`.
    fn poll_deploy_workflow(
        &self,
        workflow: &str,
        branch: &str,
    ) -> Result<Option<DeployRun>, ForgeError>;
}

/// The forge for `repo`: the configured one, or the one `origin` points at. The
/// host always comes from `origin`, which links are checked against.
pub fn select(config: &FactoryConfig, repo: &Path) -> Result<Remote, ForgeError> {
    let origin = crate::prs::remote::origin(repo).ok_or(ForgeError::InvalidInput("origin"))?;
    let provider = match config.forge {
        Forge::Auto => origin.provider,
        Forge::Github => VcsProvider::GitHub,
        Forge::Gitlab => VcsProvider::GitLab,
    };
    Ok(Remote {
        provider,
        host: origin.host,
    })
}

fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Redacted and capped text to post, with terminal escapes removed.
pub fn outbound(text: &str, max: usize) -> String {
    let clean = crate::sanitize::clean(text);
    let redacted = redact(&clean, &RedactContext::from_env()).into_string();
    cut(&redacted, max).to_string()
}

/// A one-line title: no line breaks or control characters, capped.
pub fn outbound_title(title: &str) -> Result<String, ForgeError> {
    let line: String = outbound(title, MAX_POST_BYTES)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TITLE_CHARS)
        .collect();
    let line = line.trim().to_string();
    if line.is_empty() {
        return Err(ForgeError::InvalidInput("title"));
    }
    Ok(line)
}

pub fn review_text(review: &ReviewPayload) -> String {
    outbound(
        &format!("**{}**\n\n{}", review.verdict.heading(), review.body),
        MAX_POST_BYTES,
    )
}

/// Failed-CI logs as an agent may read them: redacted, then the last
/// [`MAX_LOG_BYTES`] kept, since a failure is reported at the end.
pub fn inbound_log(text: &str) -> String {
    let clean = crate::sanitize::clean(text);
    let redacted = redact(&clean, &RedactContext::from_env()).into_string();
    if redacted.len() <= MAX_LOG_BYTES {
        return redacted;
    }
    let mut start = redacted.len() - MAX_LOG_BYTES;
    while !redacted.is_char_boundary(start) {
        start += 1;
    }
    redacted[start..].to_string()
}

pub fn check_head(head: &str) -> Result<(), ForgeError> {
    if is_commit_sha(head) {
        Ok(())
    } else {
        Err(ForgeError::InvalidInput("head commit"))
    }
}

pub fn check_pr(pr: u64) -> Result<(), ForgeError> {
    if pr == 0 {
        Err(ForgeError::InvalidInput("request number"))
    } else {
        Ok(())
    }
}

/// A workflow (GitHub) or job (GitLab) name that cannot be read as an option.
pub fn check_workflow(name: &str) -> Result<(), ForgeError> {
    let ok = !name.is_empty()
        && name.len() <= MAX_WORKFLOW_LEN
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(ForgeError::InvalidInput("workflow"))
    }
}

/// A base branch for a request or a deploy workflow: a plain name.
pub fn check_base(branch: &str) -> Result<(), ForgeError> {
    super::git::refs::valid_ref(branch).map_err(|_| ForgeError::InvalidInput("base branch"))
}

fn git_error(error: crate::factory::broker::git::GitError) -> ForgeError {
    ForgeError::Git(error.to_string())
}

/// `git push origin HEAD:refs/heads/<branch>`: never `+`, never `--force`, only
/// a `foundry/…` branch and only to `origin`.
pub fn push_foundry_branch<G: GitRunner + ?Sized>(
    git: &G,
    worktree: &Path,
    branch: &str,
) -> Result<(), ForgeError> {
    if !is_foundry_branch(branch) {
        return Err(ForgeError::InvalidInput("branch"));
    }
    let refspec = format!("HEAD:refs/heads/{branch}");
    git.run(AllowedGitSubcommand::Push, &["origin", &refspec], worktree)
        .map_err(git_error)?;
    Ok(())
}

/// Fetches `<remote_ref>` into `refs/foundry/pr/<pr>` and returns its commit.
pub fn fetch_ref<G: GitRunner>(
    git: &G,
    repo: &Path,
    pr: u64,
    remote_ref: &str,
) -> Result<String, ForgeError> {
    check_pr(pr)?;
    let local = format!("refs/foundry/pr/{pr}");
    let refspec = format!("+{remote_ref}:{local}");
    git.run(
        AllowedGitSubcommand::Fetch,
        &["--no-tags", "--quiet", "origin", &refspec],
        repo,
    )
    .map_err(git_error)?;
    let commit = format!("{local}^{{commit}}");
    let head = git
        .run(AllowedGitSubcommand::RevParse, &["--verify", &commit], repo)
        .map_err(git_error)?;
    let head = head.trim().to_string();
    check_head(&head)?;
    Ok(head)
}

/// A forge whose every call is audited before it runs, as `forge.<call>`.
pub struct AuditedForge<D: FoundryDb, F: ForgeClient> {
    repo: Repo<D>,
    forge: Arc<F>,
    actor: Actor,
}

impl<D: FoundryDb, F: ForgeClient> AuditedForge<D, F> {
    pub fn new(repo: Repo<D>, forge: Arc<F>, actor: Actor) -> Self {
        Self { repo, forge, actor }
    }

    pub fn forge(&self) -> &F {
        &self.forge
    }

    /// Audits `forge.<call>` on `subject`, then runs `op` off the async runtime.
    pub async fn call<T: Send + 'static>(
        &self,
        call: &str,
        subject: &str,
        details: Value,
        op: impl FnOnce(&F) -> Result<T, ForgeError> + Send + 'static,
    ) -> Result<T, ForgeError> {
        self.repo
            .audit(
                self.actor.clone(),
                &format!("forge.{call}"),
                subject,
                json!({ "provider": self.forge.provider(), "details": details }),
            )
            .await
            .map_err(|e| ForgeError::Audit(e.to_string()))?;
        let forge = self.forge.clone();
        tokio::task::spawn_blocking(move || op(&forge))
            .await
            .map_err(|_| ForgeError::Cli("cli_failed"))?
    }

    /// The merge, which `prs::gated_merge` audits in full.
    pub async fn merge_pr(&self, evidence: &MergeGateEvidence) -> Result<MergeReceipt, ForgeError> {
        self.forge.merge_pr(&self.repo, evidence).await
    }
}
