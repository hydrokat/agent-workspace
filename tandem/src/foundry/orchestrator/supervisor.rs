//! The supervisor: while the factory is executing a sprint, it hands the sprint's
//! ready tasks to coder slots, each in its own coding worktree, and passes every
//! finished run on to the delivery loop.
//!
//! One loop selects over store changes (nudges), finished runs, a tick and
//! shutdown. Slots are claimed under the store's write lock, so two dispatches never
//! get the same slot. On shutdown, running agents are stopped through
//! `checkpoint_and_stop` and waited for.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::scheduler::{TaskScheduler, task_slug};
use super::state_machine::OrchestratorError;
use crate::foundry::config::FactoryConfig;
use crate::foundry::git::GitManager;
use crate::foundry::git::worktrees::{GitRunner, Worktree};
use crate::foundry::runner::AgentRunner;
use crate::foundry::runner::session::{RunOutcome, WorkerRunner, WorkerSpec};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// How long shutdown waits for stopped runs to end.
const STOP_WAIT: Duration = Duration::from_secs(30);

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "supervisor".to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// The branch coding worktrees are cut from.
    pub base_branch: String,
    /// Coders running at once.
    pub coders: usize,
    pub tick: Duration,
    /// `max_workers` from the config, which the scheduler keeps within.
    pub max_workers: u32,
}

/// A coder's run has ended (or never started): the delivery loop's input.
#[derive(Debug)]
pub struct CodingDone {
    pub task: String,
    pub slot: u32,
    pub worktree: Worktree,
    pub outcome: Result<RunOutcome, String>,
}

fn is_coder(slot: &AgentSlot) -> bool {
    let role = slot
        .role
        .or_else(|| SlotRole::for_tech_role(&slot.tech_role));
    role == Some(SlotRole::Coder)
}

/// Claims the lowest idle coder slot for `task`: it is marked working on the task
/// in one locked read and write. `None` when every coder is busy.
pub async fn claim_coder_slot<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
) -> Result<Option<u32>, OrchestratorError> {
    let _writes = repo.write_guard().await;
    let mut slots: Vec<AgentSlot> = repo.list().await.map_err(storage)?;
    slots.sort_by_key(|slot| slot.slot_index);
    let Some(mut slot) = slots.into_iter().find(|slot| {
        is_coder(slot) && slot.status == SlotStatus::IdlePub && slot.current_task.is_none()
    }) else {
        return Ok(None);
    };
    slot.status = SlotStatus::Working;
    slot.current_task = Some(task.to_string());
    let index = slot.slot_index;
    repo.put(slot).await.map_err(storage)?;
    Ok(Some(index))
}

/// Gives a slot back when it still holds `task`.
async fn release_slot<D: FoundryDb>(
    repo: &Repo<D>,
    index: u32,
    task: &str,
) -> Result<(), OrchestratorError> {
    repo.update::<AgentSlot>(&format!("slot-{index}"), |slot| {
        if slot.current_task.as_deref() == Some(task) {
            slot.current_task = None;
            if slot.status == SlotStatus::Working {
                slot.status = SlotStatus::IdlePub;
            }
        }
    })
    .await
    .map_err(storage)?;
    Ok(())
}

pub struct Supervisor<D: FoundryDb, R: AgentRunner + 'static, G: GitRunner + 'static> {
    repo: Repo<D>,
    scheduler: TaskScheduler<D>,
    workers: Arc<WorkerRunner<D, R>>,
    git: Arc<GitManager<G>>,
    config: SupervisorConfig,
    done: mpsc::Sender<CodingDone>,
}

type Runs = JoinSet<CodingDone>;

impl<D: FoundryDb, R: AgentRunner + 'static, G: GitRunner + 'static> Supervisor<D, R, G> {
    pub fn new(
        repo: Repo<D>,
        workers: Arc<WorkerRunner<D, R>>,
        git: Arc<GitManager<G>>,
        config: SupervisorConfig,
        done: mpsc::Sender<CodingDone>,
    ) -> Self {
        let limits = FactoryConfig {
            max_workers: config.max_workers,
            ..FactoryConfig::default()
        };
        Self {
            scheduler: TaskScheduler::new(repo.clone(), &limits),
            repo,
            workers,
            git,
            config,
            done,
        }
    }

    /// Runs until `shutdown` turns true or its sender is dropped.
    pub async fn run(
        self,
        mut nudges: mpsc::Receiver<()>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), OrchestratorError> {
        let mut runs = Runs::new();
        let mut tick = tokio::time::interval(self.config.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    continue;
                }
                Some(joined) = runs.join_next() => {
                    if let Ok(done) = joined {
                        tokio::select! {
                            _ = self.done.send(done) => {}
                            _ = shutdown.changed() => break,
                        }
                    }
                }
                Some(()) = nudges.recv() => {}
                _ = tick.tick() => {}
            }
            if let Err(error) = self.dispatch(&mut runs).await {
                self.repo
                    .audit(
                        system(),
                        "supervisor.error",
                        "supervisor",
                        json!({ "error": error.to_string() }),
                    )
                    .await
                    .map_err(storage)?;
            }
        }
        self.workers.checkpoint_all().await;
        let _ = tokio::time::timeout(STOP_WAIT, async {
            while runs.join_next().await.is_some() {}
        })
        .await;
        runs.shutdown().await;
        Ok(())
    }

    /// Starts the next ready task when a sprint is executing and a coder is free.
    async fn dispatch(&self, runs: &mut Runs) -> Result<(), OrchestratorError> {
        if runs.len() >= self.config.coders {
            return Ok(());
        }
        let state = self.repo.factory_state().await.map_err(storage)?;
        let (FactoryStatus::ExecutingSprint, Some(sprint)) = (state.status, state.current_sprint)
        else {
            return Ok(());
        };
        let Some(task_id) = self.scheduler.ready(&sprint).await?.into_iter().next() else {
            return Ok(());
        };
        let Some(task) = self
            .repo
            .get::<TaskRecord>(&task_id)
            .await
            .map_err(storage)?
        else {
            return Ok(());
        };
        let Some(slot) = claim_coder_slot(&self.repo, &task_id).await? else {
            return Ok(());
        };
        match self.cut(&sprint, &task).await {
            Ok(worktree) => {
                self.start(runs, task_id, slot, worktree);
                Ok(())
            }
            Err(error) => self.refuse(&task_id, slot, error).await,
        }
    }

    /// The task's coding worktree, recorded on the task, which leaves the queue.
    async fn cut(&self, sprint: &str, task: &TaskRecord) -> Result<Worktree, OrchestratorError> {
        let git = self.git.clone();
        let (sprint, slug, base) = (
            sprint.to_string(),
            task_slug(task),
            self.config.base_branch.clone(),
        );
        let worktree = tokio::task::spawn_blocking(move || git.coding(&sprint, &slug, &base))
            .await
            .map_err(|e| OrchestratorError::Git(e.to_string()))??;
        let (path, branch) = (worktree.path.display().to_string(), worktree.branch.clone());
        self.repo
            .update::<TaskRecord>(&task.id, |record| {
                record.status = TaskStatus::Coding;
                record.worktree_path = Some(path);
                record.branch_name = Some(branch);
            })
            .await
            .map_err(storage)?;
        Ok(worktree)
    }

    fn start(&self, runs: &mut Runs, task: String, slot: u32, worktree: Worktree) {
        let (workers, repo) = (self.workers.clone(), self.repo.clone());
        runs.spawn(async move {
            let spec = WorkerSpec {
                slot,
                task: task.clone(),
                worktree: worktree.path.clone(),
                read_only: false,
                answers: Vec::new(),
            };
            let outcome = workers.run_worker(spec).await.map_err(|e| e.to_string());
            if outcome.is_err() {
                let _ = release_slot(&repo, slot, &task).await;
            }
            CodingDone {
                task,
                slot,
                worktree,
                outcome,
            }
        });
    }

    /// The task could not get its worktree: it fails, so it is not picked again,
    /// and its slot is given back.
    async fn refuse(
        &self,
        task: &str,
        slot: u32,
        error: OrchestratorError,
    ) -> Result<(), OrchestratorError> {
        release_slot(&self.repo, slot, task).await?;
        self.repo
            .update::<TaskRecord>(task, |record| record.status = TaskStatus::Failed)
            .await
            .map_err(storage)?;
        self.repo
            .audit(
                system(),
                "supervisor.dispatch_failed",
                task,
                json!({ "slot": slot, "error": error.to_string() }),
            )
            .await
            .map_err(storage)
    }
}
