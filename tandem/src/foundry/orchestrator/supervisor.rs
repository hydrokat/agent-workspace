//! The supervisor: while the factory is executing a sprint, it hands the sprint's
//! ready tasks to coder slots, each in its own coding worktree, and passes every
//! finished run on to the delivery loop.
//!
//! One loop selects over store changes (nudges), finished runs, a tick and
//! shutdown. Slots are claimed under the store's write lock, so two dispatches never
//! get the same slot. On shutdown, running agents are stopped through
//! `checkpoint_and_stop` and waited for.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::kb_resolver::KbResolver;
use super::recovery::Recovery;
use super::scheduler::{TaskScheduler, answers_for, task_slug};
use super::state_machine::OrchestratorError;
use crate::foundry::config::FactoryConfig;
use crate::foundry::git::GitManager;
use crate::foundry::git::worktrees::{GitRunner, Worktree};
use crate::foundry::runner::session::{RunOutcome, WorkerRunner, WorkerSpec};
use crate::foundry::runner::{AgentRunner, RunStatus};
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

/// A coder's run has ended (or never started), and so has the delivery loop it
/// led to, if any.
#[derive(Debug)]
pub struct CodingDone {
    pub task: String,
    pub slot: u32,
    pub worktree: Worktree,
    pub outcome: Result<RunOutcome, String>,
    /// How the task's delivery ended: `None` when the coder did not succeed or no
    /// delivery loop is set.
    pub delivery: Option<Result<String, String>>,
}

pub type DeliveryFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// Takes a task whose coder succeeded to a pull request ready for the user's
/// `/merge`. The result describes how it ended.
pub trait TaskDelivery: Send + Sync + 'static {
    fn deliver<'a>(
        &'a self,
        task: &'a str,
        slot: u32,
        worktree: &'a Worktree,
    ) -> DeliveryFuture<'a>;
}

pub fn slot_role(slot: &AgentSlot) -> Option<SlotRole> {
    slot.role
        .or_else(|| SlotRole::for_tech_role(&slot.tech_role))
}

/// Claims the lowest idle coder slot for `task`: it is marked working on the task
/// in one locked read and write. `None` when every coder is busy.
pub async fn claim_coder_slot<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
) -> Result<Option<u32>, OrchestratorError> {
    claim_slot(repo, task, SlotRole::Coder).await
}

/// Claims the lowest idle slot with `role` for `task`, as [`claim_coder_slot`]
/// does for coders.
pub async fn claim_slot<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
    role: SlotRole,
) -> Result<Option<u32>, OrchestratorError> {
    let _writes = repo.write_guard().await;
    let mut slots: Vec<AgentSlot> = repo.list().await.map_err(storage)?;
    slots.sort_by_key(|slot| slot.slot_index);
    let Some(mut slot) = slots.into_iter().find(|slot| {
        slot_role(slot) == Some(role)
            && slot.status == SlotStatus::IdlePub
            && slot.current_task.is_none()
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
pub async fn release_slot<D: FoundryDb>(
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
    delivery: Option<Arc<dyn TaskDelivery>>,
    kb: Option<Arc<KbResolver<D>>>,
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
            delivery: None,
            kb: None,
        }
    }

    /// A decision a coder raises is looked up in the knowledgebase first, unless it
    /// is destructive or critical. Without it, every decision goes to the user.
    pub fn with_kb(mut self, kb: Arc<KbResolver<D>>) -> Self {
        self.kb = Some(kb);
        self
    }

    /// Every task whose coder succeeds is then delivered by `delivery`, before the
    /// coder counts as free for the next task.
    pub fn with_delivery(mut self, delivery: Arc<dyn TaskDelivery>) -> Self {
        self.delivery = Some(delivery);
        self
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
        let state = self.repo.factory_state().await.map_err(storage)?;
        if state.paused && !runs.is_empty() {
            return self.pause(runs).await;
        }
        if state.paused || runs.len() >= self.config.coders {
            return Ok(());
        }
        let (FactoryStatus::ExecutingSprint, Some(sprint)) = (state.status, state.current_sprint)
        else {
            return Ok(());
        };
        // The ready set already keeps its tasks' paths apart, so every task in it
        // can start in this pass, as far as coders and slots allow.
        for task_id in self.scheduler.ready(&sprint).await? {
            if runs.len() >= self.config.coders {
                break;
            }
            let Some(task) = self
                .repo
                .get::<TaskRecord>(&task_id)
                .await
                .map_err(storage)?
            else {
                continue;
            };
            let Some(slot) = claim_coder_slot(&self.repo, &task_id).await? else {
                break;
            };
            match self.cut(&sprint, &task).await {
                Ok(worktree) => self.start(runs, task_id, slot, worktree),
                Err(error) => self.refuse(&task_id, slot, error).await?,
            }
        }
        Ok(())
    }

    /// Stops the runs as quitting the dashboard does, and queues their tasks
    /// again with their worktrees kept.
    async fn pause(&self, runs: &mut Runs) -> Result<(), OrchestratorError> {
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        let busy: Vec<u32> = slots
            .iter()
            .filter(|slot| slot.current_task.is_some())
            .map(|slot| slot.slot_index)
            .collect();
        self.workers.checkpoint_slots(&busy).await;
        let _ = tokio::time::timeout(STOP_WAIT, async {
            while runs.join_next().await.is_some() {}
        })
        .await;
        runs.shutdown().await;
        let requeued = Recovery::new(self.repo.clone(), self.git.clone())
            .requeue_in_flight()
            .await?;
        self.repo
            .audit(
                system(),
                "supervisor.paused",
                "supervisor",
                json!({ "requeued": requeued }),
            )
            .await
            .map_err(storage)
    }

    /// The task's coding worktree, recorded on the task, which leaves the queue. A
    /// task that runs again goes back into the worktree it has, or into one opened
    /// again from its branch when the folder is gone.
    async fn cut(&self, sprint: &str, task: &TaskRecord) -> Result<Worktree, OrchestratorError> {
        let git = self.git.clone();
        let (sprint, slug, base) = (
            sprint.to_string(),
            task_slug(task),
            self.config.base_branch.clone(),
        );
        let earlier = task
            .worktree_path
            .clone()
            .zip(task.branch_name.clone())
            .filter(|(path, _)| std::path::Path::new(path).is_dir());
        let branch_kept = earlier.is_none() && task.branch_name.is_some();
        let worktree = tokio::task::spawn_blocking(move || match earlier {
            Some((path, branch)) => git.existing(std::path::Path::new(&path), &branch),
            None if branch_kept => git
                .reopen(&sprint, &slug)
                .or_else(|_| git.coding(&sprint, &slug, &base)),
            None => git.coding(&sprint, &slug, &base),
        })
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
        let (delivery, kb) = (self.delivery.clone(), self.kb.clone());
        runs.spawn(async move {
            let spec = WorkerSpec {
                slot,
                task: task.clone(),
                worktree: worktree.path.clone(),
                read_only: false,
                answers: answers_for(&repo, &task).await.unwrap_or_default(),
                brief: None,
            };
            let outcome = workers.run_worker(spec).await.map_err(|e| e.to_string());
            if outcome.is_err() {
                let _ = release_slot(&repo, slot, &task).await;
            }
            let question = outcome.as_ref().ok().and_then(|run| run.question.clone());
            if let (Some(question), Some(kb)) = (&question, &kb) {
                let _ = kb.settle(question).await;
            }
            let succeeded = question.is_none()
                && matches!(&outcome, Ok(run) if run.status == RunStatus::Success);
            let delivery = match delivery {
                Some(delivery) if succeeded => Some(delivery.deliver(&task, slot, &worktree).await),
                _ => None,
            };
            CodingDone {
                task,
                slot,
                worktree,
                outcome,
                delivery,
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
