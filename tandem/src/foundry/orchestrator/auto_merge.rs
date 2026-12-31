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
use crate::prs::gated_merge::{MergeError, MergeTarget, execute_permitted_merge};
use crate::prs::remote::Remote;
use crate::sanitize::clean;

const MAX_TITLE_CHARS: usize = 80;
/// How long after an attempt the merge may still be running, in this or in another
/// screen.
const UNDER_WAY_SECS: f64 = 120.0;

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

fn turned_on(factory_dir: &Path) -> bool {
    FactoryConfig::load(factory_dir, &Seed::default()).is_ok_and(|c| c.auto_merge)
}

async fn confirmed<D: FoundryDb>(repo: &Repo<D>) -> bool {
    Confirmation::AutoMerge.holds(repo).await.unwrap_or(false)
}

/// Whether the user has turned auto-merge on and confirmed it. A setting that cannot
/// be read counts as off.
pub async fn is_on<D: FoundryDb>(repo: &Repo<D>, factory_dir: &Path) -> bool {
    turned_on(factory_dir) && confirmed(repo).await
}

/// Turned on, but not confirmed by the user, so nothing is merged.
pub async fn unconfirmed<D: FoundryDb>(repo: &Repo<D>, factory_dir: &Path) -> bool {
    turned_on(factory_dir) && !confirmed(repo).await
}

/// The id of the audit record written just before a merge. It also marks the commit
/// as tried, so no commit is tried twice, not even after a restart.
fn attempt_id(pull: &str, head: &str) -> String {
    format!("auto-merge:{pull}:{head}")
}

fn kept_id(pull: &str, head: &str) -> String {
    format!("auto-merge-kept:{pull}:{head}")
}

/// The record a cancel writes so that `head` stays the user's to merge, whatever
/// sprint runs later.
pub(super) fn kept_record(pull: &str, head: &str, actor: &Actor, at: f64) -> AuditRecord {
    AuditRecord {
        id: kept_id(pull, head),
        at,
        actor: actor.clone(),
        action: "auto-merge.kept".to_string(),
        subject: pull.to_string(),
        details: json!({ "head": head }),
    }
}

/// Why a request of `task` is left alone however ready it is.
async fn waiting<D: FoundryDb>(
    repo: &Repo<D>,
    task: &TaskRecord,
    pull: &str,
    head: Option<&str>,
) -> Result<Option<&'static str>, MergeCheckError> {
    let state = repo.get::<FactoryState>(FACTORY_STATE_ID).await;
    let state = state.map_err(storage)?.unwrap_or_default();
    if task.sprint.is_none() || task.sprint != state.current_sprint {
        return Ok(Some("its sprint is not running."));
    }
    if state.paused {
        return Ok(Some("the Foundry is paused."));
    }
    let Some(head) = head else {
        return Ok(None);
    };
    let kept = repo.get::<AuditRecord>(&kept_id(pull, head)).await;
    Ok(kept.map_err(storage)?.map(|_| "its sprint was cancelled."))
}

/// When the commit was tried, if it was.
async fn tried<D: FoundryDb>(
    repo: &Repo<D>,
    pull: &str,
    head: &str,
) -> Result<Option<f64>, MergeCheckError> {
    let record = repo.get::<AuditRecord>(&attempt_id(pull, head)).await;
    Ok(record.map_err(storage)?.map(|attempt| attempt.at))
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

fn not_merged(pull: &PullRequestRecord, why: &str) -> String {
    format!(
        "{} ({}) was not merged automatically: {why}",
        request_label(pull.provider, pull.pr_number),
        pull.head_sha.get(..7).unwrap_or(&pull.head_sha)
    )
}

/// Leaves the request to the user. `about` keeps it to one card per commit and reason.
/// Returns the line that says why.
async fn leave<D: FoundryDb>(
    repo: &Repo<D>,
    task: &TaskRecord,
    pull: &PullRequestRecord,
    about: &str,
    why: &str,
) -> Result<String, MergeCheckError> {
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
    .await?;
    Ok(not_merged(pull, why))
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
    if tried(repo, &pull.id, &pull.head_sha).await?.is_none() {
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
        .any(|q| q.is_open() && q.task.as_deref() == Some(task)))
}

/// One look at every ready task, after the forge was polled for `seen`. It merges at
/// most one request, because each merge moves the base branch of the others. Returns
/// why a request that looked mergeable, or failed, was left to the user.
pub async fn step<D: FoundryDb>(
    repo: &Repo<D>,
    factory_dir: &Path,
    seen: &BTreeMap<String, PrStatus>,
    checkout_of: &CheckoutOf<'_>,
) -> Result<Vec<String>, MergeCheckError> {
    let mut held = Vec::new();
    let tasks: Vec<TaskRecord> = repo.list().await.map_err(storage)?;
    let tasks: BTreeMap<String, TaskRecord> = tasks
        .into_iter()
        .filter(|t| t.status == TaskStatus::MergeReady)
        .map(|t| (t.id.clone(), t))
        .collect();
    if tasks.is_empty() {
        return Ok(held);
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

    if !is_on(repo, factory_dir).await {
        return Ok(held);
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
        let head = match &status.verdict {
            Some(Readiness::Ready { evidence }) => Some(evidence.head_sha.as_str()),
            _ => None,
        };
        if let Some(why) = waiting(repo, task, &pull.id, head).await? {
            if head.is_some() {
                held.push(not_merged(pull, why));
            }
            continue;
        }
        match &status.verdict {
            Some(Readiness::Ready { evidence }) => {
                if let Some(at) = tried(repo, &pull.id, &evidence.head_sha).await? {
                    if repo.now() - at >= UNDER_WAY_SECS {
                        held.push(leave(repo, task, pull, "tried", UNCONFIRMED).await?);
                    }
                } else if asked(repo, &task.id).await? {
                    let why = "A question about it is open.";
                    held.push(leave(repo, task, pull, "question", why).await?);
                } else if merge(repo, factory_dir, task, pull, checkout_of, &mut held).await? {
                    return Ok(held);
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
                    held.push(leave(repo, task, pull, &why, &why).await?);
                }
            }
            None => {}
        }
    }
    Ok(held)
}

const UNCONFIRMED: &str = "The forge did not confirm the automatic merge of this commit.";

/// Checks the request live and merges it. Says whether it was merged.
async fn merge<D: FoundryDb>(
    repo: &Repo<D>,
    factory_dir: &Path,
    task: &TaskRecord,
    pull: &PullRequestRecord,
    checkout_of: &CheckoutOf<'_>,
    held: &mut Vec<String>,
) -> Result<bool, MergeCheckError> {
    let Some(checkout) = checkout_of(pull) else {
        held.push(not_merged(pull, "its repository has no origin remote."));
        return Ok(false);
    };
    let Ok(Readiness::Ready { evidence }) = readiness(repo, checkout.probe, &pull.id).await else {
        return Ok(false);
    };
    let head = evidence.head_sha.clone();
    // The check took a while: a pause, a cancel or a question may have come meanwhile.
    if waiting(repo, task, &pull.id, Some(&head)).await?.is_some()
        || asked(repo, &task.id).await?
        || tried(repo, &pull.id, &head).await?.is_some()
        || !is_on(repo, factory_dir).await
    {
        return Ok(false);
    }
    let target = MergeTarget {
        repo: &checkout.path,
        remote: &checkout.remote,
    };
    let attempt = attempt_id(&pull.id, &head);
    match execute_permitted_merge(repo, &target, &evidence, &attempt, &checkout.runner).await {
        Ok(_) => {
            merged(repo, task, pull, &head).await?;
            return Ok(true);
        }
        // Another screen has this commit.
        Err(MergeError::AlreadyTried) => {}
        Err(_) => {
            if tried(repo, &pull.id, &head).await?.is_some() {
                held.push(leave(repo, task, pull, "tried", UNCONFIRMED).await?);
            }
        }
    }
    Ok(false)
}
