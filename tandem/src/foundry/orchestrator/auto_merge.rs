//! Merges the Foundry's own requests, when the user has turned that on.
//!
//! It needs both the `auto_merge` setting and the user's confirmation, and it acts
//! only on tasks that are `MERGE_READY`. The verdict is the one `/merge` uses, read
//! again live before each merge. Whatever is not ready stays with the user, with one
//! card that says why. It never takes a next step, so it cannot "merge anyway".

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use super::merge::{
    MergeCheckError, MergeProbe, Readiness, Reason, readiness, record_merged, request_label,
    request_ref,
};
use super::pr_status::PrStatus;
use super::preempt::ORCHESTRATOR_SLOT;
use crate::foundry::config::{FactoryConfig, Seed};
use crate::foundry::runner::settings::Confirmation;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::{Repo, sha256_hex};
use crate::prs::CliRunner;
use crate::prs::gated_merge::{MergeTarget, execute_permitted_merge};
use crate::prs::remote::Remote;
use crate::sanitize::clean;

const MAX_TITLE_CHARS: usize = 80;

/// The repository of a request and how to reach its forge.
pub struct Checkout {
    pub path: PathBuf,
    pub remote: Remote,
    pub probe: Arc<dyn MergeProbe>,
    pub runner: CliRunner,
}

pub type CheckoutOf<'a> = dyn Fn(&PullRequestRecord) -> Option<Checkout> + Send + Sync + 'a;

fn storage(error: impl std::fmt::Display) -> MergeCheckError {
    MergeCheckError::Storage(error.to_string())
}

/// Whether the user has turned auto-merge on and confirmed it. A setting that cannot
/// be read counts as off.
pub async fn is_on<D: FoundryDb>(repo: &Repo<D>, factory_dir: &Path) -> bool {
    FactoryConfig::load(factory_dir, &Seed::default()).is_ok_and(|c| c.auto_merge)
        && Confirmation::AutoMerge.holds(repo).await.unwrap_or(false)
}

/// The id of the audit record written just before a merge. It also marks the commit
/// as tried, so no commit is tried twice, not even after a restart.
fn attempt_id(pull: &str, head: &str) -> String {
    format!("auto-merge:{pull}:{head}")
}

async fn tried<D: FoundryDb>(
    repo: &Repo<D>,
    pull: &str,
    head: &str,
) -> Result<bool, MergeCheckError> {
    let record = repo.get::<AuditRecord>(&attempt_id(pull, head)).await;
    Ok(record.map_err(storage)?.is_some())
}

async fn card<D: FoundryDb>(
    repo: &Repo<D>,
    id: String,
    task: &TaskRecord,
    kind: MessageKind,
    payload: serde_json::Value,
) -> Result<(), MergeCheckError> {
    let seen = repo.get::<AgentMessageRecord>(&id).await.map_err(storage)?;
    if seen.is_some() {
        return Ok(());
    }
    repo.send_message(AgentMessageRecord {
        id,
        from_slot: None,
        to_slot: ORCHESTRATOR_SLOT,
        sprint: task.sprint.clone(),
        task: Some(task.id.clone()),
        kind,
        payload,
        status: MessageStatus::Unread,
        created_at: repo.now(),
    })
    .await
    .map(|_| ())
    .map_err(storage)
}

/// Leaves the request to the user. `about` keeps it to one card per commit and reason.
async fn leave<D: FoundryDb>(
    repo: &Repo<D>,
    task: &TaskRecord,
    pull: &PullRequestRecord,
    about: &str,
    why: &str,
) -> Result<(), MergeCheckError> {
    let key = format!("{}\n{}\n{about}", pull.id, pull.head_sha);
    let text = format!(
        "{} needs you. {why} /merge {}",
        request_label(pull.provider, pull.pr_number),
        request_ref(pull.provider, pull.pr_number)
    );
    card(
        repo,
        format!("auto-merge-wait-{}", sha256_hex(key.as_bytes())),
        task,
        MessageKind::PrReady,
        json!({
            "reason": "auto_merge_waits",
            "pr": pull.id,
            "number": pull.pr_number,
            "url": pull.url,
            "text": text,
        }),
    )
    .await
}

async fn merged<D: FoundryDb>(
    repo: &Repo<D>,
    task: &TaskRecord,
    pull: &PullRequestRecord,
    head: &str,
) -> Result<(), MergeCheckError> {
    record_merged(repo, &pull.id).await.map_err(storage)?;
    let title: String = clean(&task.title).chars().take(MAX_TITLE_CHARS).collect();
    let text = format!(
        "Merged automatically: {} {title} ({}, {}).",
        task.code,
        request_label(pull.provider, pull.pr_number),
        head.get(..7).unwrap_or(head)
    );
    card(
        repo,
        format!("auto-merged-{}-{head}", pull.id),
        task,
        MessageKind::StatusNote,
        json!({ "text": text }),
    )
    .await
}

/// Records and announces a merge that auto-merge tried and did not get to record.
/// Says whether it had tried this commit.
pub(super) async fn finish<D: FoundryDb>(
    repo: &Repo<D>,
    task: &TaskRecord,
    pull: &PullRequestRecord,
) -> Result<bool, MergeCheckError> {
    if !tried(repo, &pull.id, &pull.head_sha).await? {
        return Ok(false);
    }
    merged(repo, task, pull, &pull.head_sha).await?;
    Ok(true)
}

/// Reasons that pass by themselves, or that mean there is nothing left to merge.
fn settles_itself(reason: &Reason, checks: usize) -> bool {
    match reason {
        Reason::CiPending => checks > 0,
        Reason::CiRunning | Reason::MergeabilityUnknown | Reason::Closed | Reason::Merged => true,
        _ => false,
    }
}

async fn asked<D: FoundryDb>(repo: &Repo<D>, task: &str) -> Result<bool, MergeCheckError> {
    let questions: Vec<QuestionRecord> = repo.list().await.map_err(storage)?;
    Ok(questions
        .iter()
        .any(|q| q.status == QuestionStatus::Pending && q.task.as_deref() == Some(task)))
}

/// One look at every ready task, after the forge was polled for `seen`. It merges at
/// most one request, because each merge moves the base branch of the others.
pub async fn step<D: FoundryDb>(
    repo: &Repo<D>,
    factory_dir: &Path,
    seen: &BTreeMap<String, PrStatus>,
    checkout_of: &CheckoutOf<'_>,
) -> Result<(), MergeCheckError> {
    let tasks: Vec<TaskRecord> = repo.list().await.map_err(storage)?;
    let tasks: BTreeMap<String, TaskRecord> = tasks
        .into_iter()
        .filter(|t| t.status == TaskStatus::MergeReady)
        .map(|t| (t.id.clone(), t))
        .collect();
    if tasks.is_empty() {
        return Ok(());
    }
    let pulls: Vec<PullRequestRecord> = repo.list().await.map_err(storage)?;
    let ready: Vec<(&TaskRecord, PullRequestRecord)> = pulls
        .into_iter()
        .filter_map(|p| Some((tasks.get(p.task.as_deref()?)?, p)))
        .collect();

    // A merge that finished on the forge while the dashboard was closed.
    for (task, pull) in ready.iter().filter(|(_, p)| p.state == PrState::Merged) {
        finish(repo, task, pull).await?;
    }

    let state = repo.get::<FactoryState>(FACTORY_STATE_ID).await;
    let paused = state.map_err(storage)?.is_some_and(|s| s.paused);
    if paused || !is_on(repo, factory_dir).await {
        return Ok(());
    }
    let cycles: Vec<ReviewCycleRecord> = repo.list().await.map_err(storage)?;
    let reviewed: BTreeSet<&str> = cycles.iter().map(|c| c.pull_request.as_str()).collect();
    for (task, pull) in &ready {
        // Anyone can open a request from a branch with the same name. Only one that the
        // Foundry reviewed is its own.
        if pull.state != PrState::Open || !reviewed.contains(pull.id.as_str()) {
            continue;
        }
        let Some(status) = seen.get(&pull.id).filter(|s| !s.unavailable) else {
            continue;
        };
        match &status.verdict {
            Some(Readiness::Ready { evidence }) => {
                if tried(repo, &pull.id, &evidence.head_sha).await? {
                    leave(repo, task, pull, "tried", UNCONFIRMED).await?;
                } else if asked(repo, &task.id).await? {
                    leave(repo, task, pull, "question", "A question about it is open.").await?;
                } else if merge(repo, factory_dir, task, pull, checkout_of).await? {
                    return Ok(());
                }
            }
            Some(Readiness::NotReady { reasons, .. } | Readiness::Blocked { reasons, .. }) => {
                let checks = status.checks.len();
                let why: Vec<String> = reasons
                    .iter()
                    .filter(|r| !settles_itself(r, checks))
                    .map(|r| match r {
                        Reason::CiPending => "It has no CI checks.".to_string(),
                        reason => reason.text(),
                    })
                    .collect();
                if !why.is_empty() {
                    let why = why.join(" ");
                    leave(repo, task, pull, &why, &why).await?;
                }
            }
            None => {}
        }
    }
    Ok(())
}

const UNCONFIRMED: &str = "The forge did not confirm the automatic merge of this commit.";

/// Checks the request live and merges it. Says whether it was merged.
async fn merge<D: FoundryDb>(
    repo: &Repo<D>,
    factory_dir: &Path,
    task: &TaskRecord,
    pull: &PullRequestRecord,
    checkout_of: &CheckoutOf<'_>,
) -> Result<bool, MergeCheckError> {
    let Some(checkout) = checkout_of(pull) else {
        return Ok(false);
    };
    let Ok(Readiness::Ready { evidence }) = readiness(repo, checkout.probe, &pull.id).await else {
        return Ok(false);
    };
    let head = evidence.head_sha.clone();
    if tried(repo, &pull.id, &head).await? || !is_on(repo, factory_dir).await {
        return Ok(false);
    }
    let target = MergeTarget {
        repo: &checkout.path,
        remote: &checkout.remote,
    };
    let attempt = attempt_id(&pull.id, &head);
    let done = execute_permitted_merge(repo, &target, &evidence, &attempt, &checkout.runner).await;
    if done.is_ok() {
        merged(repo, task, pull, &head).await?;
        return Ok(true);
    }
    if tried(repo, &pull.id, &head).await? {
        leave(repo, task, pull, "tried", UNCONFIRMED).await?;
    }
    Ok(false)
}
