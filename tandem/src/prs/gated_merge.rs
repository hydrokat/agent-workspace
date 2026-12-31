//! The only code allowed to merge a pull or merge request.
//!
//! `tests/tos_guard.rs` rejects a merge command anywhere else. A merge needs the
//! gates to pass (or a user's acknowledgement of the exact gates being bypassed),
//! is bound to the commit that was reviewed, and is audited before it runs.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::gh::{self, is_commit_sha};
use super::glab;
use super::model::{CiStatus, VcsProvider};
use super::remote::Remote;
use super::runner::{CliRunner, RunError};
use crate::factory::approval::AGENT_ENV_VARS;
use crate::foundry::runner::settings::Confirmation;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{Actor, ActorKind, AuditRecord};
use crate::foundry::store::repo::{Repo, sha256_hex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeGate {
    Review,
    Ci,
    Staging,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagingGate {
    Passed,
    NotConfigured,
    Pending,
    Failed,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeGateEvidence {
    pub provider: VcsProvider,
    pub pr_number: u64,
    pub head_sha: String,
    pub review_rounds: u32,
    pub open_review_issues: u32,
    pub ci_status: CiStatus,
    pub staging_status: StagingGate,
}

impl MergeGateEvidence {
    /// The gates that do not pass, in a fixed order.
    pub fn unmet(&self) -> Vec<MergeGate> {
        let mut unmet = Vec::new();
        if self.review_rounds < 1 || self.open_review_issues > 0 {
            unmet.push(MergeGate::Review);
        }
        if self.ci_status != CiStatus::Passed {
            unmet.push(MergeGate::Ci);
        }
        if !matches!(
            self.staging_status,
            StagingGate::Passed | StagingGate::NotConfigured
        ) {
            unmet.push(MergeGate::Staging);
        }
        unmet
    }

    /// [`unmet`](Self::unmet), with staging counted only once it has failed or
    /// timed out: a sprint's staging runs after its requests are merged.
    pub fn unmet_before_staging(&self) -> Vec<MergeGate> {
        let mut unmet = self.unmet();
        if matches!(
            self.staging_status,
            StagingGate::Pending | StagingGate::Passed | StagingGate::NotConfigured
        ) {
            unmet.retain(|g| *g != MergeGate::Staging);
        }
        unmet
    }
}

#[derive(Debug, Clone)]
pub struct MergeTarget<'a> {
    pub repo: &'a Path,
    pub remote: &'a Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForceMergeAck {
    pub pr_number: u64,
    pub head_sha: String,
    pub bypassed_gates: Vec<MergeGate>,
    pub acknowledged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReceipt {
    pub pr_number: u64,
    pub head_sha: String,
}

/// Every message is fixed text: nothing from a CLI's output is kept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MergeError {
    #[error("the merge gates are not met: {0:?}")]
    GatesNotMet(Vec<MergeGate>),
    #[error("the head commit changed since it was reviewed")]
    ShaMismatch,
    #[error("the request is not open for merging")]
    NotMergeable,
    #[error("invalid merge input: {0}")]
    InvalidInput(&'static str),
    #[error("a force merge is for the user only")]
    UserOnly,
    #[error("the acknowledgement does not match what is being bypassed")]
    AckMismatch,
    #[error("automatic merging is not turned on")]
    NotConfirmed,
    #[error("an automatic merge of this commit was already tried")]
    AlreadyTried,
    #[error("the CLI failed: {0}")]
    Cli(&'static str),
    #[error("the audit log could not be written: {0}")]
    Audit(String),
}

const MERGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The real runner for a merge: the usual bounds, but a longer timeout.
pub fn default_merge_runner(provider: VcsProvider) -> CliRunner {
    let bin = match provider {
        VcsProvider::GitHub => "gh",
        VcsProvider::GitLab => "glab",
    };
    super::runner::command_runner(
        PathBuf::from(bin),
        MERGE_TIMEOUT,
        super::runner::MAX_OUTPUT_BYTES,
    )
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "integrator".to_string(),
    }
}

fn subject(evidence: &MergeGateEvidence) -> String {
    let provider = match evidence.provider {
        VcsProvider::GitHub => "github",
        VcsProvider::GitLab => "gitlab",
    };
    format!("{provider}:{}", evidence.pr_number)
}

fn audit_error(error: impl std::fmt::Display) -> MergeError {
    MergeError::Audit(error.to_string())
}

fn digest(evidence: &MergeGateEvidence) -> String {
    sha256_hex(&serde_json::to_vec(evidence).unwrap_or_default())
}

fn validate(evidence: &MergeGateEvidence) -> Result<(), MergeError> {
    if evidence.pr_number == 0 {
        return Err(MergeError::InvalidInput("request number"));
    }
    if !is_commit_sha(&evidence.head_sha) {
        return Err(MergeError::InvalidInput("head commit"));
    }
    Ok(())
}

fn cli_reason(provider: VcsProvider, error: RunError) -> &'static str {
    match provider {
        VcsProvider::GitHub => gh::failure_reason(error),
        VcsProvider::GitLab => glab::failure_reason(error),
    }
}

async fn run_cli(
    target: &MergeTarget<'_>,
    runner: &CliRunner,
    args: Vec<String>,
) -> Result<String, MergeError> {
    let provider = target.remote.provider;
    let runner = runner.clone();
    let cwd = target.repo.to_path_buf();
    let out = tokio::task::spawn_blocking(move || runner(&cwd, &args))
        .await
        .map_err(|_| MergeError::Cli("cli_failed"))?
        .map_err(|e| MergeError::Cli(cli_reason(provider, e)))?;
    if out.code != 0 {
        return Err(MergeError::Cli(match provider {
            VcsProvider::GitHub => gh::exit_reason(&out.stderr),
            VcsProvider::GitLab => glab::exit_reason(&out.stderr),
        }));
    }
    Ok(out.stdout)
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

/// The live head commit, checking the request is still open and not a draft.
async fn live_head(
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    runner: &CliRunner,
) -> Result<String, MergeError> {
    let number = evidence.pr_number.to_string();
    let invalid = || MergeError::Cli("invalid_output");
    match evidence.provider {
        VcsProvider::GitHub => {
            let args = strings(&["pr", "view", &number, "--json", "headRefOid,state,isDraft"]);
            let body: Value = serde_json::from_str(&run_cli(target, runner, args).await?)
                .map_err(|_| invalid())?;
            let open = body["state"].as_str() == Some("OPEN") && body["isDraft"] != json!(true);
            if !open {
                return Err(MergeError::NotMergeable);
            }
            Ok(body["headRefOid"].as_str().ok_or_else(invalid)?.to_string())
        }
        VcsProvider::GitLab => {
            let args = strings(&["mr", "view", &number, "--output", "json"]);
            let body: Value = serde_json::from_str(&run_cli(target, runner, args).await?)
                .map_err(|_| invalid())?;
            let open = body["state"].as_str() == Some("opened") && body["draft"] != json!(true);
            if !open {
                return Err(MergeError::NotMergeable);
            }
            Ok(body["sha"].as_str().ok_or_else(invalid)?.to_string())
        }
    }
}

fn merge_args(evidence: &MergeGateEvidence) -> Vec<String> {
    let number = evidence.pr_number.to_string();
    match evidence.provider {
        VcsProvider::GitHub => strings(&[
            "pr",
            "merge",
            &number,
            "--squash",
            "--match-head-commit",
            &evidence.head_sha,
        ]),
        // glab turns auto-merge on by default; this merges now or fails.
        VcsProvider::GitLab => strings(&[
            "mr",
            "merge",
            &number,
            "--squash",
            "--sha",
            &evidence.head_sha,
            "--yes",
            "--auto-merge=false",
        ]),
    }
}

async fn refuse<D: FoundryDb>(
    repo: &Repo<D>,
    evidence: &MergeGateEvidence,
    actor: Actor,
    details: Value,
) -> Result<(), MergeError> {
    repo.audit(actor, "merge.refused", &subject(evidence), details)
        .await
        .map_err(audit_error)
}

async fn checked_head<D: FoundryDb>(
    repo: &Repo<D>,
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    actor: &Actor,
    runner: &CliRunner,
) -> Result<(), MergeError> {
    let result = match live_head(target, evidence, runner).await {
        Ok(live) if live == evidence.head_sha => return Ok(()),
        Ok(_) => MergeError::ShaMismatch,
        Err(error) => error,
    };
    let reason = match &result {
        MergeError::ShaMismatch => "sha_mismatch",
        MergeError::NotMergeable => "not_mergeable",
        _ => "head_lookup_failed",
    };
    refuse(
        repo,
        evidence,
        actor.clone(),
        json!({ "reason": reason, "head_sha": evidence.head_sha }),
    )
    .await?;
    Err(result)
}

async fn merge_audited<D: FoundryDb>(
    repo: &Repo<D>,
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    actor: Actor,
    runner: &CliRunner,
) -> Result<MergeReceipt, MergeError> {
    let subject = subject(evidence);
    match run_cli(target, runner, merge_args(evidence)).await {
        Ok(_) => {
            repo.audit(
                actor,
                "merge.completed",
                &subject,
                json!({ "head_sha": evidence.head_sha }),
            )
            .await
            .map_err(audit_error)?;
            Ok(MergeReceipt {
                pr_number: evidence.pr_number,
                head_sha: evidence.head_sha.clone(),
            })
        }
        Err(error) => {
            let reason = match &error {
                MergeError::Cli(reason) => *reason,
                _ => "merge_failed",
            };
            repo.audit(
                actor,
                "merge.failed",
                &subject,
                json!({ "head_sha": evidence.head_sha, "reason": reason }),
            )
            .await
            .map_err(audit_error)?;
            Err(error)
        }
    }
}

/// Merges when review, CI and staging all pass for `evidence.head_sha` and the
/// request still points at that commit. Fails closed otherwise.
pub async fn execute_auto_merge<D: FoundryDb>(
    repo: &Repo<D>,
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    runner: &CliRunner,
) -> Result<MergeReceipt, MergeError> {
    validate(evidence)?;
    let actor = system();
    let unmet = evidence.unmet();
    if !unmet.is_empty() {
        refuse(
            repo,
            evidence,
            actor,
            json!({ "unmet": unmet, "head_sha": evidence.head_sha }),
        )
        .await?;
        return Err(MergeError::GatesNotMet(unmet));
    }
    checked_head(repo, target, evidence, &actor, runner).await?;

    repo.audit(
        actor.clone(),
        "merge.auto_executed",
        &subject(evidence),
        json!({
            "provider": evidence.provider,
            "pr_number": evidence.pr_number,
            "head_sha": evidence.head_sha,
            "review_rounds": evidence.review_rounds,
            "open_review_issues": evidence.open_review_issues,
            "ci_status": evidence.ci_status,
            "staging_status": evidence.staging_status,
            "evidence_digest": digest(evidence),
        }),
    )
    .await
    .map_err(audit_error)?;
    merge_audited(repo, target, evidence, actor, runner).await
}

/// A merge the user allowed in advance with the `auto_merge` setting, by the same
/// gates as their own `/merge`. The user's confirmation is read last, so turning the
/// setting off stops it up to the merge itself. `attempt` is the id of the audit
/// record written before the merge; a second call with the same id merges nothing.
pub async fn execute_permitted_merge<D: FoundryDb>(
    repo: &Repo<D>,
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    attempt: &str,
    runner: &CliRunner,
) -> Result<MergeReceipt, MergeError> {
    validate(evidence)?;
    let actor = system();
    let unmet = evidence.unmet_before_staging();
    if !unmet.is_empty() {
        let details = json!({ "unmet": unmet, "head_sha": evidence.head_sha });
        refuse(repo, evidence, actor, details).await?;
        return Err(MergeError::GatesNotMet(unmet));
    }
    let tried = repo
        .get::<AuditRecord>(attempt)
        .await
        .map_err(audit_error)?;
    if tried.is_some() {
        return Err(MergeError::AlreadyTried);
    }
    checked_head(repo, target, evidence, &actor, runner).await?;

    let confirmation = repo
        .get::<AuditRecord>(&Confirmation::AutoMerge.id())
        .await
        .map_err(audit_error)?
        .filter(|c| c.actor.kind == ActorKind::User);
    let Some(confirmation) = confirmation else {
        let details = json!({ "reason": "not_confirmed", "head_sha": evidence.head_sha });
        refuse(repo, evidence, actor, details).await?;
        return Err(MergeError::NotConfirmed);
    };
    let claim = AuditRecord {
        id: attempt.to_string(),
        at: repo.now(),
        actor: actor.clone(),
        action: "merge.auto_executed".to_string(),
        subject: subject(evidence),
        details: json!({
            "provider": evidence.provider,
            "pr_number": evidence.pr_number,
            "head_sha": evidence.head_sha,
            "review_rounds": evidence.review_rounds,
            "open_review_issues": evidence.open_review_issues,
            "ci_status": evidence.ci_status,
            "staging_status": evidence.staging_status,
            "confirmed_at": confirmation.at,
            "confirmed_by": confirmation.actor,
            "evidence_digest": digest(evidence),
        }),
    };
    if !repo.put_new(claim).await.map_err(audit_error)? {
        return Err(MergeError::AlreadyTried);
    }
    merge_audited(repo, target, evidence, actor, runner).await
}

/// The user's `/merge` of a request found ready: review and CI pass for
/// `evidence.head_sha`, and staging has not failed. Staging that has not run
/// yet does not hold it back, because it runs once the sprint's requests are
/// merged. User only, like a force merge, and bound to the checked commit.
pub async fn execute_user_merge<D: FoundryDb>(
    repo: &Repo<D>,
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    actor: &Actor,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
    runner: &CliRunner,
) -> Result<MergeReceipt, MergeError> {
    validate(evidence)?;
    let agent_marked = AGENT_ENV_VARS
        .iter()
        .any(|name| env(name).is_some_and(|v| !v.trim().is_empty()));
    if actor.kind != ActorKind::User || agent_marked {
        refuse(
            repo,
            evidence,
            actor.clone(),
            json!({ "reason": "user_only", "head_sha": evidence.head_sha }),
        )
        .await?;
        return Err(MergeError::UserOnly);
    }
    let unmet = evidence.unmet_before_staging();
    if !unmet.is_empty() {
        refuse(
            repo,
            evidence,
            actor.clone(),
            json!({ "unmet": unmet, "head_sha": evidence.head_sha }),
        )
        .await?;
        return Err(MergeError::GatesNotMet(unmet));
    }
    checked_head(repo, target, evidence, actor, runner).await?;

    repo.audit(
        actor.clone(),
        "merge.user_executed",
        &subject(evidence),
        json!({
            "provider": evidence.provider,
            "pr_number": evidence.pr_number,
            "head_sha": evidence.head_sha,
            "verdict": "ready",
            "review_rounds": evidence.review_rounds,
            "open_review_issues": evidence.open_review_issues,
            "ci_status": evidence.ci_status,
            "staging_status": evidence.staging_status,
            "evidence_digest": digest(evidence),
        }),
    )
    .await
    .map_err(audit_error)?;
    merge_audited(repo, target, evidence, actor.clone(), runner).await
}

/// A user's merge past gates that have not passed. `ack` must name exactly the
/// gates that are unmet and the commit being merged. `env` is the caller's
/// environment: an agent's markers refuse the call even under a user's name.
pub async fn execute_force_merge<D: FoundryDb>(
    repo: &Repo<D>,
    target: &MergeTarget<'_>,
    evidence: &MergeGateEvidence,
    actor: &Actor,
    ack: &ForceMergeAck,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
    runner: &CliRunner,
) -> Result<MergeReceipt, MergeError> {
    validate(evidence)?;
    let agent_marked = AGENT_ENV_VARS
        .iter()
        .any(|name| env(name).is_some_and(|v| !v.trim().is_empty()));
    if actor.kind != ActorKind::User || agent_marked {
        refuse(
            repo,
            evidence,
            actor.clone(),
            json!({ "reason": "user_only", "head_sha": evidence.head_sha }),
        )
        .await?;
        return Err(MergeError::UserOnly);
    }

    let unmet = evidence.unmet();
    let mut named = ack.bypassed_gates.clone();
    named.sort_by_key(|g| *g as u8);
    named.dedup();
    let matches = ack.acknowledged
        && ack.pr_number == evidence.pr_number
        && ack.head_sha == evidence.head_sha
        && named == unmet;
    if !matches {
        refuse(
            repo,
            evidence,
            actor.clone(),
            json!({ "reason": "ack_mismatch", "unmet": unmet, "head_sha": evidence.head_sha }),
        )
        .await?;
        return Err(MergeError::AckMismatch);
    }
    checked_head(repo, target, evidence, actor, runner).await?;

    repo.audit(
        actor.clone(),
        "merge.force_executed",
        &subject(evidence),
        json!({
            "provider": evidence.provider,
            "pr_number": evidence.pr_number,
            "head_sha": evidence.head_sha,
            "bypassed_gates": unmet,
            "acknowledged": ack.acknowledged,
            "evidence_digest": digest(evidence),
        }),
    )
    .await
    .map_err(audit_error)?;
    merge_audited(repo, target, evidence, actor.clone(), runner).await
}
