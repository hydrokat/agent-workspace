//! `/cancel-sprint`: ends a running or stuck sprint. It stops the sprint's agents,
//! queues what was unfinished and dismisses its questions. Branches, worktrees and
//! requests stay.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::json;
use tokio::time::{Instant, sleep, timeout_at};

use super::auto_merge::kept_record;
use super::cleanup::cleanup_question_id;
use super::merge::request_label;
use super::state_machine::{OrchestratorError, TransitionCommand};
use super::supervisor::release_slot;
use super::{Orchestrator, StateEffect, TransitionRequest};
use crate::foundry::orchestrator::preempt::WorkerControl;
use crate::foundry::runner::AgentRunner;
use crate::foundry::runner::session::WorkerRunner;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::WriteBack;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// How long the agents get to save their sessions and end.
pub const STOP_LIMIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

fn counted(count: usize, what: &str) -> String {
    match (count, what.strip_suffix("ch")) {
        (1, _) => format!("1 {what}"),
        (_, Some(_)) => format!("{count} {what}es"),
        _ => format!("{count} {what}s"),
    }
}

/// What a cancel stops, queues and keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CancelSummary {
    pub sprint: String,
    pub specs: Vec<String>,
    pub agents: usize,
    pub requeued: usize,
    pub branches: Vec<String>,
    pub worktrees: Vec<String>,
    pub requests: Vec<String>,
    /// Tasks queued whose file could not be changed.
    pub unwritten: Vec<String>,
}

impl CancelSummary {
    fn again(&self) -> String {
        let spec = self.specs.first().map_or("<spec>", String::as_str);
        format!("To run it again: /plan {spec}, then /build.")
    }

    /// What the user is asked to confirm.
    pub fn plan(&self) -> Vec<String> {
        let returns = if self.requeued == 1 {
            "returns"
        } else {
            "return"
        };
        let mut kept = vec![
            counted(self.branches.len(), "branch"),
            counted(self.worktrees.len(), "worktree"),
        ];
        kept.extend(self.requests.iter().map(|r| format!("open {r}")));
        vec![
            format!(
                "Stops {}. {} {returns} to the queue.",
                counted(self.agents, "agent"),
                counted(self.requeued, "task")
            ),
            format!("Kept: {}.", kept.join(", ")),
            self.again(),
        ]
    }

    /// What was done, naming everything that was kept.
    pub fn done(&self) -> String {
        let listed = |names: &[String]| {
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        };
        let by_hand = if self.unwritten.is_empty() {
            String::new()
        } else {
            format!(
                "Set these to Pending in their task files first: {}. ",
                self.unwritten.join(", ")
            )
        };
        format!(
            "{} is cancelled. Stopped {}; {} back in the queue. Kept branches: {}. \
             Kept worktrees: {}. Open requests: {}. {by_hand}{}",
            self.sprint,
            counted(self.agents, "agent"),
            counted(self.requeued, "task"),
            listed(&self.branches),
            listed(&self.worktrees),
            listed(&self.requests),
            self.again()
        )
    }
}

/// The status a task of a cancelled sprint is left with. One with a request keeps
/// its status only where no agent has to act on it: any other is queued again, and
/// its next run finds the request.
fn after_cancel(status: TaskStatus, has_request: bool) -> TaskStatus {
    match status {
        TaskStatus::Merged => status,
        TaskStatus::MergeReady | TaskStatus::Failed if has_request => status,
        _ => TaskStatus::Queued,
    }
}

/// The records of the running sprint as they are now.
struct Sprint {
    id: String,
    tasks: Vec<TaskRecord>,
    requests: Vec<PullRequestRecord>,
    busy: Vec<AgentSlot>,
}

impl Sprint {
    /// `also` are tasks that stay the sprint's wherever a sync has put them since.
    async fn read<D: FoundryDb>(
        repo: &Repo<D>,
        id: &str,
        also: &BTreeSet<&str>,
    ) -> Result<Self, OrchestratorError> {
        let mut tasks: Vec<TaskRecord> = repo.list().await.map_err(storage)?;
        tasks.retain(|t| t.sprint.as_deref() == Some(id) || also.contains(t.id.as_str()));
        let ids: BTreeSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        let of_sprint = |task: &Option<String>| task.as_deref().is_some_and(|t| ids.contains(t));
        let mut requests: Vec<PullRequestRecord> = repo.list().await.map_err(storage)?;
        requests.retain(|p| p.state != PrState::Closed && of_sprint(&p.task));
        let mut busy: Vec<AgentSlot> = repo.list().await.map_err(storage)?;
        busy.retain(|s| of_sprint(&s.current_task));
        Ok(Self {
            id: id.to_string(),
            tasks,
            requests,
            busy,
        })
    }

    fn has_request(&self, task: &str) -> bool {
        self.requests
            .iter()
            .any(|p| p.task.as_deref() == Some(task))
    }

    fn summary(&self) -> CancelSummary {
        let unfinished = |t: &&TaskRecord| t.status != TaskStatus::Merged;
        let specs: BTreeSet<&String> = self
            .tasks
            .iter()
            .filter(unfinished)
            .filter_map(|t| t.spec.as_ref())
            .collect();
        CancelSummary {
            sprint: self.id.clone(),
            specs: specs.into_iter().cloned().collect(),
            agents: self.busy.len(),
            requeued: self
                .tasks
                .iter()
                .filter(|t| {
                    let after = after_cancel(t.status, self.has_request(&t.id));
                    after == TaskStatus::Queued && t.status != TaskStatus::Queued
                })
                .count(),
            branches: self
                .tasks
                .iter()
                .filter_map(|t| t.branch_name.clone())
                .collect(),
            worktrees: self
                .tasks
                .iter()
                .filter_map(|t| t.worktree_path.clone())
                .filter(|path| Path::new(path).is_dir())
                .collect(),
            requests: self
                .requests
                .iter()
                .filter(|p| p.state == PrState::Open)
                .map(|p| request_label(p.provider, p.pr_number))
                .collect(),
            unwritten: Vec::new(),
        }
    }
}

async fn running_sprint<D: FoundryDb>(repo: &Repo<D>) -> Result<Sprint, OrchestratorError> {
    let state = repo.factory_state().await.map_err(storage)?;
    let id = state
        .current_sprint
        .ok_or_else(|| OrchestratorError::NotReady("no sprint is running".to_string()))?;
    Sprint::read(repo, &id, &BTreeSet::new()).await
}

/// What a cancel would do, without doing it.
pub async fn preview<D: FoundryDb>(repo: &Repo<D>) -> Result<CancelSummary, OrchestratorError> {
    Ok(running_sprint(repo).await?.summary())
}

/// Stops the sprint's agents, waits for them at most `limit`, and only then ends
/// the sprint, in one write. If it is cut off, or the agents do not stop, the
/// sprint stays paused and can be cancelled again.
pub async fn cancel_sprint<D: FoundryDb, R: AgentRunner + 'static>(
    orchestrator: &Orchestrator<D>,
    repo: &Repo<D>,
    workers: &WorkerRunner<D, R>,
    actor: Actor,
    limit: Duration,
) -> Result<CancelSummary, OrchestratorError> {
    let command = TransitionCommand::CancelSprint;
    orchestrator.check(&command, &actor).await?;
    let before = running_sprint(repo).await?;
    let summary = before.summary();
    let statuses: BTreeMap<&str, TaskStatus> = before
        .tasks
        .iter()
        .map(|t| (t.id.as_str(), t.status))
        .collect();
    // Keeps the supervisor from starting anything while the agents are stopped.
    repo.update::<FactoryState>(FACTORY_STATE_ID, |state| state.paused = true)
        .await
        .map_err(storage)?;

    let slots: Vec<u32> = before.busy.iter().map(|s| s.slot_index).collect();
    let deadline = Instant::now() + limit;
    // Asked to save their sessions first. One that does not end is judged below.
    let _ = timeout_at(deadline, workers.checkpoint_slots(&slots)).await;
    let still_running = || {
        OrchestratorError::NotReady(
            "the agents did not stop in time, so the sprint is only paused; \
             run /cancel-sprint again"
                .to_string(),
        )
    };
    // Held until the sprint is ended, so no run starts in between.
    let _dispatching = loop {
        let dispatching = timeout_at(deadline, workers.dispatching.lock())
            .await
            .map_err(|_| still_running())?;
        let running: Vec<&AgentSlot> = before
            .busy
            .iter()
            .filter(|s| workers.is_running(s))
            .collect();
        if *dispatching == 0 && running.is_empty() {
            break dispatching;
        }
        drop(dispatching);
        if Instant::now() >= deadline {
            return Err(still_running());
        }
        for slot in running {
            // It may have ended since it was asked.
            let _ = workers.interrupt(slot);
        }
        sleep(POLL).await;
    };
    for slot in &before.busy {
        if let Some(task) = &slot.current_task {
            release_slot(repo, slot.slot_index, task).await?;
        }
    }

    // Takes in what the task files say now, so that queueing is written after it.
    // A file that cannot be read fails its own write below, which names it.
    let _ = orchestrator.sync.sync_all().await;
    // The sync moves a task whose spec a later sprint also lists.
    let own: BTreeSet<&str> = statuses.keys().copied().collect();
    let now = Sprint::read(repo, &before.id, &own).await?;
    let cycles: Vec<ReviewCycleRecord> = repo.list().await.map_err(storage)?;
    let mut records = Vec::new();
    let mut queued = Vec::new();
    for task in &now.tasks {
        let was = statuses
            .get(task.id.as_str())
            .copied()
            .unwrap_or(task.status);
        let status = after_cancel(task.status, now.has_request(&task.id));
        if status == TaskStatus::Queued && was != TaskStatus::Queued {
            queued.push(task.id.clone());
        }
        if status != task.status {
            let mut task = task.clone();
            task.status = status;
            records.push(repo.upsert_write(task).map_err(storage)?);
        }
        if matches!(status, TaskStatus::Queued | TaskStatus::Merged) {
            continue;
        }
        // Auto-merge never takes back a commit the cancel left to the user.
        for pull in now
            .requests
            .iter()
            .filter(|p| p.task.as_ref() == Some(&task.id))
        {
            let reviewed = cycles.iter().filter(|c| c.pull_request == pull.id);
            let heads: BTreeSet<&str> = reviewed
                .map(|c| c.head_sha.as_str())
                .chain([pull.head_sha.as_str()])
                .collect();
            for head in heads {
                let kept = kept_record(&pull.id, head, &actor, repo.now());
                records.push(repo.upsert_write(kept).map_err(storage)?);
            }
        }
    }
    let ids: BTreeSet<&str> = now.tasks.iter().map(|t| t.id.as_str()).collect();
    let questions: Vec<QuestionRecord> = repo.list().await.map_err(storage)?;
    let deploys = format!("question-deploy-{}-", before.id);
    let mut elsewhere: Vec<TaskRecord> = repo.list().await.map_err(storage)?;
    elsewhere.retain(|t| !ids.contains(t.id.as_str()));
    for mut question in questions {
        let open = question.is_open();
        let task = question.task.as_deref();
        // One whose task has left for another sprint keeps holding its merge there.
        let of_sprint = task.is_some_and(|t| ids.contains(t))
            || (question.sprint.as_deref() == Some(&before.id)
                && !elsewhere
                    .iter()
                    .any(|other| Some(other.id.as_str()) == task));
        // A gate reads a dismissed question as "no" for good, so these go.
        let gate = question.id.starts_with(&deploys)
            || question.id == cleanup_question_id(&before.id)
            || (open && of_sprint && question.id.starts_with("question-probe-"));
        if gate {
            records.push(repo.delete_write::<QuestionRecord>(&question.id));
        } else if open && of_sprint {
            question.status = QuestionStatus::Dismissed;
            question.resolved_at = Some(repo.now());
            records.push(repo.upsert_write(question).map_err(storage)?);
        }
    }

    // A deploy check cut off here would time out at once if picked up again.
    let runs: Vec<DeployRunRecord> = repo.list().await.map_err(storage)?;
    for run in runs
        .iter()
        .filter(|r| r.sprint == before.id && r.finished_at.is_none())
    {
        records.push(repo.delete_write::<DeployRunRecord>(&run.id));
    }

    orchestrator
        .apply_with(
            TransitionRequest {
                command,
                actor: actor.clone(),
                correlation_id: None,
            },
            StateEffect::Cancel { records },
        )
        .await?;
    // A task file left "In Progress" or "Blocked" would undo the queueing on the
    // next sync.
    let mut summary = summary;
    for task in &now.tasks {
        let queued = after_cancel(task.status, now.has_request(&task.id)) == TaskStatus::Queued;
        let (Some(spec), Some(_), true) = (&task.spec, &task.file_path, queued) else {
            continue;
        };
        let change = WriteBack {
            spec: spec.clone(),
            task: task.code.clone(),
            ticks: Vec::new(),
            status: Some(TaskStatus::Queued),
        };
        if orchestrator
            .sync
            .write_back_checklist_and_status(change)
            .await
            .is_err()
        {
            summary.unwritten.push(task.id.clone());
        }
    }
    repo.audit(
        actor,
        "sprint.cancelled",
        &before.id,
        json!({
            "queued": queued,
            "branches": summary.branches,
            "worktrees": summary.worktrees,
            "requests": summary.requests,
        }),
    )
    .await
    .map_err(storage)?;
    Ok(summary)
}
