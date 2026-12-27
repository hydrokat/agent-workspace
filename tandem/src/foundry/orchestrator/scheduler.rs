//! Which tasks may start, what happens when one keeps failing, and how a question
//! to the user takes a task out of the way without stopping the others.

use std::collections::HashMap;

use serde_json::json;

use super::state_machine::OrchestratorError;
use crate::foundry::config::FactoryConfig;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// Failed verifications after which a task is halted for the user.
pub const MAX_RETRIES: u32 = 3;

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_workers: usize,
    /// Keep one slot free for a reviewer while pull requests wait for review.
    pub reserve_reviewer: bool,
    /// Keep one slot free for the integrator while pull requests are in CI.
    pub reserve_integrator: bool,
}

/// Names a task inside a sprint, so equal task codes of different specs stay apart.
pub fn task_slug(task: &TaskRecord) -> String {
    let phase = task.spec.as_deref().and_then(|spec| {
        let mut parts = spec.split('-');
        let (letter, number) = (parts.next()?, parts.next()?);
        (letter == "p" && !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
            .then(|| format!("p-{number}"))
    });
    match phase {
        Some(phase) => format!("{phase}-{}", task.code),
        None => task.code.clone(),
    }
}

/// The fixed directory part of a path or glob: `src/**/*.rs` is `src`, and a
/// glob with no fixed part (`*.rs`) is the whole tree, `""`.
pub fn path_prefix(path: &str) -> String {
    let path = path.trim().trim_start_matches("./");
    let fixed: Vec<&str> = path
        .split('/')
        .take_while(|part| !part.contains(['*', '?', '[', '{']))
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    fixed.join("/")
}

/// Equal paths, or one inside the other, compared by whole path components
/// after globs are cut to their fixed prefix. The whole tree overlaps anything.
pub fn paths_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (path_prefix(a), path_prefix(b));
    a.is_empty()
        || b.is_empty()
        || a == b
        || a.starts_with(&format!("{b}/"))
        || b.starts_with(&format!("{a}/"))
}

/// A task with a live run: coding, or on its way through delivery.
fn is_active(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Coding
            | TaskStatus::PrOpen
            | TaskStatus::InReview
            | TaskStatus::Remediating
            | TaskStatus::WaitingCi
    )
}

fn dependency_id(task: &TaskRecord, dependency: &str) -> String {
    match &task.spec {
        Some(spec) => format!("{spec}/{dependency}"),
        None => dependency.to_string(),
    }
}

/// The tasks of `sprint` that can start now, in task id order: pending, every
/// dependency merged, touching no file an unmerged task in flight or an already
/// chosen task touches, and within the worker limit. Tasks in flight (coding or
/// in delivery) count against the limit; one waiting for the user's `/merge`
/// only keeps its paths. A task with no owned paths runs alone.
pub fn ready_tasks(tasks: &[TaskRecord], sprint: &str, limits: Limits) -> Vec<String> {
    let status: HashMap<&str, TaskStatus> =
        tasks.iter().map(|t| (t.id.as_str(), t.status)).collect();
    let in_sprint = |task: &&TaskRecord| task.sprint.as_deref() == Some(sprint);
    let holding: Vec<&TaskRecord> = tasks
        .iter()
        .filter(in_sprint)
        .filter(|t| is_active(t.status) || t.status == TaskStatus::MergeReady)
        .collect();
    let active = holding.iter().filter(|t| is_active(t.status)).count();

    let reserved = usize::from(limits.reserve_reviewer) + usize::from(limits.reserve_integrator);
    let mut capacity = limits
        .max_workers
        .saturating_sub(reserved)
        .saturating_sub(active);
    let mut claimed: Vec<&str> = holding
        .iter()
        .flat_map(|t| t.owned_paths.iter().map(String::as_str))
        .collect();
    let mut alone = holding.iter().any(|t| t.owned_paths.is_empty());
    let mut started = holding.len();

    let mut pending: Vec<&TaskRecord> = tasks
        .iter()
        .filter(in_sprint)
        .filter(|t| t.status == TaskStatus::Queued)
        .collect();
    pending.sort_by(|a, b| a.id.cmp(&b.id));

    let mut chosen = Vec::new();
    for task in pending {
        if capacity == 0 || alone {
            break;
        }
        let merged = task.depends_on.iter().all(|dependency| {
            status.get(dependency_id(task, dependency).as_str()) == Some(&TaskStatus::Merged)
        });
        if !merged {
            continue;
        }
        if task.owned_paths.is_empty() {
            if started > 0 {
                continue;
            }
            alone = true;
        } else if task
            .owned_paths
            .iter()
            .any(|path| claimed.iter().any(|held| paths_overlap(path, held)))
        {
            continue;
        }
        claimed.extend(task.owned_paths.iter().map(String::as_str));
        capacity -= 1;
        started += 1;
        chosen.push(task.id.clone());
    }
    chosen
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub retry_count: u32,
    pub blocked: bool,
}

pub struct TaskScheduler<D: FoundryDb> {
    repo: Repo<D>,
    max_workers: usize,
}

impl<D: FoundryDb> TaskScheduler<D> {
    pub fn new(repo: Repo<D>, config: &FactoryConfig) -> Self {
        Self {
            repo,
            max_workers: config.max_workers as usize,
        }
    }

    /// Task ids of `sprint` that can start now, from the stored tasks and the
    /// configured worker limit.
    pub async fn ready(&self, sprint: &str) -> Result<Vec<String>, OrchestratorError> {
        let tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        let waiting = |wanted: &[TaskStatus]| {
            tasks
                .iter()
                .any(|t| t.sprint.as_deref() == Some(sprint) && wanted.contains(&t.status))
        };
        let limits = Limits {
            max_workers: self.max_workers,
            reserve_reviewer: waiting(&[TaskStatus::PrOpen, TaskStatus::InReview]),
            reserve_integrator: waiting(&[TaskStatus::Remediating, TaskStatus::WaitingCi]),
        };
        Ok(ready_tasks(&tasks, sprint, limits))
    }

    pub(crate) async fn running_task(&self, id: &str) -> Result<TaskRecord, OrchestratorError> {
        match self.repo.get::<TaskRecord>(id).await.map_err(storage)? {
            Some(task) if task.status == TaskStatus::Coding => Ok(task),
            _ => Err(OrchestratorError::NotReady(format!(
                "{id} is not a running task"
            ))),
        }
    }

    /// Returns the slot a task was running in to the pool and remembers what it did last.
    async fn free_slot(&self, task_id: &str) -> Result<Option<AgentSlot>, OrchestratorError> {
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        let Some(mut slot) = slots
            .into_iter()
            .find(|slot| slot.current_task.as_deref() == Some(task_id))
        else {
            return Ok(None);
        };
        slot.last_task = slot.current_task.take();
        slot.status = SlotStatus::IdlePub;
        self.repo.put(slot.clone()).await.map_err(storage)?;
        Ok(Some(slot))
    }

    fn system() -> Actor {
        Actor {
            kind: ActorKind::System,
            id: "scheduler".to_string(),
        }
    }

    /// Counts a failed verification. The third one halts the task, frees its slot
    /// and records an alert, so a failing task cannot loop and spend tokens forever.
    pub async fn fail_verification(&self, task_id: &str) -> Result<Failure, OrchestratorError> {
        let _writes = self.repo.write_guard().await;
        let mut task = self.running_task(task_id).await?;
        task.retry_count += 1;
        let blocked = task.retry_count >= MAX_RETRIES;
        if blocked {
            task.status = TaskStatus::BlockedUser;
        }
        let outcome = Failure {
            retry_count: task.retry_count,
            blocked,
        };
        let sprint = task.sprint.clone();
        self.repo.put(task).await.map_err(storage)?;
        if blocked {
            self.free_slot(task_id).await?;
            self.repo
                .audit(
                    Self::system(),
                    "orchestrator.circuit_breaker",
                    task_id,
                    json!({ "retry_count": outcome.retry_count, "sprint": sprint }),
                )
                .await
                .map_err(storage)?;
        }
        Ok(outcome)
    }

    /// Lets the user put a task the breaker halted back in the queue with fresh retries.
    pub async fn reset_blocked(
        &self,
        task_id: &str,
        actor: &Actor,
    ) -> Result<(), OrchestratorError> {
        if actor.kind != ActorKind::User {
            return Err(OrchestratorError::UserOnlyGate {
                command: "ResetBlockedTask",
            });
        }
        let _writes = self.repo.write_guard().await;
        let blocked = |task: &TaskRecord| {
            task.status == TaskStatus::BlockedUser && task.retry_count >= MAX_RETRIES
        };
        let mut task = match self
            .repo
            .get::<TaskRecord>(task_id)
            .await
            .map_err(storage)?
        {
            Some(task) if blocked(&task) => task,
            _ => {
                return Err(OrchestratorError::NotReady(format!(
                    "{task_id} was not halted by the circuit breaker"
                )));
            }
        };
        task.status = TaskStatus::Queued;
        task.retry_count = 0;
        self.repo.put(task).await.map_err(storage)?;
        self.repo
            .audit(
                actor.clone(),
                "orchestrator.reset_blocked",
                task_id,
                json!({}),
            )
            .await
            .map_err(storage)
    }

    /// Asks the user a question for a running task. The task waits as `BLOCKED`
    /// and its slot goes back to the pool, so other tasks keep going. Returns the
    /// question id.
    pub async fn escalate_question(
        &self,
        task_id: &str,
        kind: QuestionKind,
        prompt: &str,
        options: Vec<String>,
    ) -> Result<String, OrchestratorError> {
        self.escalate_checked(task_id, kind, prompt, options, Vec::new(), None)
            .await
    }

    /// Like `escalate_question`, for a question the knowledgebase could not answer:
    /// the card shows which files were checked and why they did not settle it.
    pub async fn escalate_checked(
        &self,
        task_id: &str,
        kind: QuestionKind,
        prompt: &str,
        options: Vec<String>,
        kb_checked_paths: Vec<String>,
        kb_vagueness_reason: Option<String>,
    ) -> Result<String, OrchestratorError> {
        let _writes = self.repo.write_guard().await;
        let mut task = self.running_task(task_id).await?;
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        let asked_by = slots
            .iter()
            .find(|slot| slot.current_task.as_deref() == Some(task_id))
            .map_or_else(|| task_id.to_string(), |slot| slot.id.clone());

        let id = uuid::Uuid::new_v4().to_string();
        self.repo
            .put(QuestionRecord {
                severity: None,
                id: id.clone(),
                sprint: task.sprint.clone(),
                task: Some(task_id.to_string()),
                kind,
                prompt: prompt.to_string(),
                options,
                answer: None,
                kb_checked_paths,
                kb_vagueness_reason,
                status: QuestionStatus::Pending,
                actor: Actor {
                    kind: ActorKind::Agent,
                    id: asked_by,
                },
                progress_pct: 0,
                resolved_at: None,
                repo_id: None,
                room_id: None,
                priority: None,
            })
            .await
            .map_err(storage)?;
        task.status = TaskStatus::BlockedUser;
        self.repo.put(task).await.map_err(storage)?;
        self.free_slot(task_id).await?;
        Ok(id)
    }

    /// Records the user's answer and, once every question of the task is answered,
    /// puts the task back in the queue. Agents cannot answer.
    pub async fn answer_question(
        &self,
        id: &str,
        answer: &str,
        actor: &Actor,
    ) -> Result<QuestionRecord, OrchestratorError> {
        if actor.kind == ActorKind::Agent {
            return Err(OrchestratorError::UserOnlyGate {
                command: "AnswerQuestion",
            });
        }
        let question = self
            .repo
            .answer_question(id, answer, actor.clone())
            .await
            .map_err(storage)?;
        let Some(task_id) = question.task.clone() else {
            return Ok(question);
        };

        let _writes = self.repo.write_guard().await;
        let others: Vec<QuestionRecord> = self.repo.list().await.map_err(storage)?;
        let waiting = others.iter().any(|other| {
            other.status == QuestionStatus::Pending && other.task.as_deref() == Some(&task_id)
        });
        if let Some(mut task) = self
            .repo
            .get::<TaskRecord>(&task_id)
            .await
            .map_err(storage)?
            && !waiting
            && task.status == TaskStatus::BlockedUser
            && task.retry_count < MAX_RETRIES
        {
            task.status = TaskStatus::Queued;
            self.repo.put(task).await.map_err(storage)?;
        }
        Ok(question)
    }

    /// Drops the user's question: the task it blocks will not be done, so it
    /// fails and gives back any slot it still holds. Agents cannot dismiss.
    pub async fn dismiss_question(&self, id: &str, actor: &Actor) -> Result<(), OrchestratorError> {
        if actor.kind != ActorKind::User {
            return Err(OrchestratorError::UserOnlyGate {
                command: "DismissQuestion",
            });
        }
        let task = {
            let _writes = self.repo.write_guard().await;
            let mut question = match self.repo.get::<QuestionRecord>(id).await.map_err(storage)? {
                Some(question) if question.status == QuestionStatus::Pending => question,
                _ => {
                    return Err(OrchestratorError::NotReady(format!(
                        "{id} is not a pending question"
                    )));
                }
            };
            question.status = QuestionStatus::Dismissed;
            question.actor = actor.clone();
            let task = question.task.clone();
            self.repo.put(question).await.map_err(storage)?;
            if let Some(task_id) = &task {
                if let Some(mut record) = self
                    .repo
                    .get::<TaskRecord>(task_id)
                    .await
                    .map_err(storage)?
                {
                    record.status = TaskStatus::Failed;
                    self.repo.put(record).await.map_err(storage)?;
                }
                self.free_slot(task_id).await?;
            }
            task
        };
        self.repo
            .audit(
                actor.clone(),
                "question.dismissed",
                id,
                json!({ "task": task }),
            )
            .await
            .map_err(storage)
    }

    /// `(question, answer)` pairs to give the task's next run as context.
    pub async fn answers_for(
        &self,
        task_id: &str,
    ) -> Result<Vec<(String, String)>, OrchestratorError> {
        answers_for(&self.repo, task_id).await
    }
}

/// `(question, answer)` pairs of the task's answered questions, for its next run.
pub async fn answers_for<D: FoundryDb>(
    repo: &Repo<D>,
    task_id: &str,
) -> Result<Vec<(String, String)>, OrchestratorError> {
    let questions: Vec<QuestionRecord> = repo.list().await.map_err(storage)?;
    let mut answered: Vec<(String, String)> = questions
        .into_iter()
        .filter(|q| q.task.as_deref() == Some(task_id) && q.status == QuestionStatus::Answered)
        .filter_map(|q| q.answer.map(|answer| (q.prompt, answer)))
        .collect();
    answered.sort();
    Ok(answered)
}
