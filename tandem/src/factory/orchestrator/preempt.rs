//! Hotfix preemption: a hotfix takes every worker slot. Running workers are asked to
//! checkpoint, the interrupted sprint goes on the preempt stack, and a finished
//! hotfix pops it again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::time::{Instant, sleep};

use super::state_machine::{OrchestratorError, TransitionCommand};
use super::worktrees::{GitRunner, Worktree, WorktreeManager, valid_ref};
use super::{Orchestrator, StateEffect, TransitionRequest};
use crate::factory::foundry_db::models::*;
use crate::factory::foundry_db::repo::Repo;
use crate::factory::foundry_db::{FoundryDb, FoundryDbError};

/// Where workers send their checkpoint acknowledgements.
pub const ORCHESTRATOR_SLOT: u32 = 0;
const MAX_DESCRIPTION_CHARS: usize = 500;

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

/// Reaches the worker processes. The runner supplies the real one; it writes to
/// each job's control inbox.
pub trait WorkerControl: Send + Sync {
    /// Asks the worker in `slot` to save its work and answer with a `STATUS_NOTE`
    /// message to [`ORCHESTRATOR_SLOT`] whose payload is `{"checkpoint": <task>}`.
    fn request_checkpoint(&self, slot: &AgentSlot, task: &str) -> Result<(), OrchestratorError>;

    fn interrupt(&self, slot: &AgentSlot) -> Result<(), OrchestratorError>;
}

#[derive(Debug, Clone, Copy)]
pub struct PreemptConfig {
    pub checkpoint_timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for PreemptConfig {
    fn default() -> Self {
        Self {
            checkpoint_timeout: Duration::from_secs(30),
            poll_interval: Duration::from_millis(250),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotfixStarted {
    pub id: String,
    pub worktree: Worktree,
    /// Tasks whose workers were stopped, back in the queue with their worktrees kept.
    pub paused_tasks: Vec<String>,
    /// The paused tasks whose worker did not checkpoint in time and was interrupted.
    pub interrupted: Vec<String>,
}

fn validate_description(description: &str) -> Result<(), OrchestratorError> {
    let text = description.trim();
    if text.is_empty()
        || text.chars().count() > MAX_DESCRIPTION_CHARS
        || text.chars().any(char::is_control)
    {
        return Err(OrchestratorError::PreconditionFailed(
            "the hotfix description must be 1 to 500 characters on one line",
        ));
    }
    Ok(())
}

pub struct Preemptor<D: FoundryDb, G: GitRunner + 'static, C: WorkerControl> {
    orchestrator: Arc<Orchestrator<D>>,
    repo: Repo<D>,
    worktrees: Arc<WorktreeManager<G>>,
    control: C,
    config: PreemptConfig,
}

impl<D: FoundryDb, G: GitRunner + 'static, C: WorkerControl> Preemptor<D, G, C> {
    pub fn new(
        orchestrator: Arc<Orchestrator<D>>,
        repo: Repo<D>,
        worktrees: Arc<WorktreeManager<G>>,
        control: C,
        config: PreemptConfig,
    ) -> Self {
        Self {
            orchestrator,
            repo,
            worktrees,
            control,
            config,
        }
    }

    /// Starts a hotfix. Only the user may, and not past the stack limit. Every
    /// running worker is asked to checkpoint and interrupted if it does not
    /// answer in time; its task goes back to the queue with its worktree intact.
    pub async fn trigger_hotfix(
        &self,
        actor: Actor,
        description: &str,
        base_branch: &str,
    ) -> Result<HotfixStarted, OrchestratorError> {
        validate_description(description)?;
        valid_ref(base_branch)?;
        let before = self
            .orchestrator
            .check(&TransitionCommand::TriggerHotfix, &actor)
            .await?;

        let id = format!("hf-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let worktree = self.create_worktree(&id, base_branch).await?;
        let (paused_tasks, interrupted, failed) = self.pause_workers().await?;

        self.repo
            .put(SprintRecord {
                id: id.clone(),
                file_path: String::new(),
                content_hash: String::new(),
                status: "open".to_string(),
                progress_pct: 0.0,
                is_hotfix: true,
                staging_url: None,
                synced_at: self.repo.now(),
            })
            .await
            .map_err(storage)?;
        let frame = PreemptFrame {
            sprint_id: before.current_sprint.clone(),
            spec_id: before.current_spec.clone(),
            paused_tasks: paused_tasks.clone(),
            paused_at: self.repo.now(),
            phase: Some(before.status),
            hotfix_id: Some(id.clone()),
        };
        self.orchestrator
            .apply_with(
                TransitionRequest {
                    command: TransitionCommand::TriggerHotfix,
                    actor: actor.clone(),
                    correlation_id: Some(id.clone()),
                },
                StateEffect::Preempt {
                    frame,
                    hotfix_sprint: id.clone(),
                },
            )
            .await?;
        self.repo
            .audit(
                actor,
                "orchestrator.hotfix_started",
                &id,
                json!({
                    "description": description.trim(),
                    "base_branch": base_branch,
                    "branch": worktree.branch,
                    "paused_tasks": paused_tasks,
                    "interrupted": interrupted,
                    "interrupt_errors": failed,
                }),
            )
            .await
            .map_err(storage)?;
        Ok(HotfixStarted {
            id,
            worktree,
            paused_tasks,
            interrupted,
        })
    }

    async fn create_worktree(&self, id: &str, base: &str) -> Result<Worktree, OrchestratorError> {
        let (worktrees, id, base) = (self.worktrees.clone(), id.to_string(), base.to_string());
        tokio::task::spawn_blocking(move || worktrees.create_hotfix(&id, &base))
            .await
            .map_err(|e| OrchestratorError::Git(e.to_string()))?
    }

    /// Returns the paused task ids, the ones that had to be interrupted, and any
    /// interrupt that could not be delivered.
    async fn pause_workers(
        &self,
    ) -> Result<(Vec<String>, Vec<String>, Vec<String>), OrchestratorError> {
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        let mut running: Vec<AgentSlot> = slots
            .into_iter()
            .filter(|slot| slot.status == SlotStatus::Working && slot.current_task.is_some())
            .collect();
        running.sort_by_key(|slot| slot.slot_index);

        let mut waiting: BTreeMap<u32, String> = BTreeMap::new();
        let mut unsent: BTreeSet<u32> = BTreeSet::new();
        for slot in &mut running {
            let task = slot.current_task.clone().unwrap_or_default();
            slot.status = SlotStatus::PausedHotfix;
            self.repo.put(slot.clone()).await.map_err(storage)?;
            match self.control.request_checkpoint(slot, &task) {
                Ok(()) => {
                    waiting.insert(slot.slot_index, task);
                }
                Err(_) => {
                    unsent.insert(slot.slot_index);
                }
            }
        }

        let deadline = Instant::now() + self.config.checkpoint_timeout;
        while !waiting.is_empty() {
            self.collect_checkpoints(&mut waiting).await?;
            if waiting.is_empty() || Instant::now() >= deadline {
                break;
            }
            sleep(self.config.poll_interval).await;
        }

        let mut interrupted = Vec::new();
        let mut failed = Vec::new();
        for slot in &running {
            let task = slot.current_task.clone().unwrap_or_default();
            if waiting.contains_key(&slot.slot_index) || unsent.contains(&slot.slot_index) {
                interrupted.push(task);
                if let Err(error) = self.control.interrupt(slot) {
                    failed.push(format!("slot {}: {error}", slot.slot_index));
                }
            }
        }
        interrupted.sort();
        interrupted.dedup();

        let _writes = self.repo.write_guard().await;
        let mut paused_tasks = Vec::new();
        for mut slot in running {
            let Some(task_id) = slot.current_task.take() else {
                continue;
            };
            if let Some(mut task) = self
                .repo
                .get::<TaskRecord>(&task_id)
                .await
                .map_err(storage)?
                && task.status == TaskStatus::InProgress
            {
                task.status = TaskStatus::Pending;
                self.repo.put(task).await.map_err(storage)?;
            }
            slot.last_task = Some(task_id.clone());
            self.repo.put(slot).await.map_err(storage)?;
            paused_tasks.push(task_id);
        }
        paused_tasks.sort();
        Ok((paused_tasks, interrupted, failed))
    }

    async fn collect_checkpoints(
        &self,
        waiting: &mut BTreeMap<u32, String>,
    ) -> Result<(), OrchestratorError> {
        let inbox = self
            .repo
            .unread_messages(ORCHESTRATOR_SLOT)
            .await
            .map_err(storage)?;
        for message in inbox {
            let answered = message.kind == MessageKind::StatusNote
                && message
                    .from_slot
                    .zip(message.payload["checkpoint"].as_str())
                    .is_some_and(|(from, task)| waiting.get(&from).is_some_and(|w| w == task));
            if answered && let Some(from) = message.from_slot {
                waiting.remove(&from);
                self.repo
                    .ack_message(&message.id, ORCHESTRATOR_SLOT)
                    .await
                    .map_err(storage)?;
            }
        }
        Ok(())
    }

    /// Ends the hotfix on top of the stack: restores the interrupted phase, spec and
    /// sprint, and frees the slots the hotfix held. Paused tasks are already queued.
    pub async fn resume_from_preempt_stack(
        &self,
        actor: Actor,
    ) -> Result<FactoryState, OrchestratorError> {
        resume_hotfix(&self.orchestrator, &self.repo, actor).await
    }
}

/// Pops the top preempt frame and frees the slots a hotfix paused.
pub(crate) async fn resume_hotfix<D: FoundryDb>(
    orchestrator: &Orchestrator<D>,
    repo: &Repo<D>,
    actor: Actor,
) -> Result<FactoryState, OrchestratorError> {
    let top = repo
        .factory_state()
        .await
        .map_err(storage)?
        .preempt_stack
        .last()
        .cloned();
    let state = orchestrator
        .apply_with(
            TransitionRequest {
                command: TransitionCommand::HotfixCompleted,
                actor: actor.clone(),
                correlation_id: top.as_ref().and_then(|frame| frame.hotfix_id.clone()),
            },
            StateEffect::Resume,
        )
        .await?;

    let _writes = repo.write_guard().await;
    let slots: Vec<AgentSlot> = repo.list().await.map_err(storage)?;
    for mut slot in slots {
        if slot.status == SlotStatus::PausedHotfix {
            slot.status = SlotStatus::IdlePub;
            repo.put(slot).await.map_err(storage)?;
        }
    }
    let frame = top.unwrap_or(PreemptFrame {
        sprint_id: None,
        spec_id: None,
        paused_tasks: Vec::new(),
        paused_at: 0.0,
        phase: None,
        hotfix_id: None,
    });
    repo.audit(
        actor,
        "orchestrator.hotfix_resumed",
        frame.hotfix_id.as_deref().unwrap_or("hotfix"),
        json!({
            "phase": frame.phase,
            "sprint": frame.sprint_id,
            "spec": frame.spec_id,
            "paused_tasks": frame.paused_tasks,
        }),
    )
    .await
    .map_err(storage)?;
    Ok(state)
}
