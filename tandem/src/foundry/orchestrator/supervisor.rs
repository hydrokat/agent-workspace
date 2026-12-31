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

use super::idle;
use super::kb_resolver::KbResolver;
use super::preempt::CHECKPOINT_MESSAGE;
use super::recovery::Recovery;
use super::scheduler::{TaskScheduler, answers_for, task_slug};
use super::staffing::staff;
use super::state_machine::OrchestratorError;
use crate::foundry::config::FactoryConfig;
use crate::foundry::git::worktrees::{GitRunner, Worktree};
use crate::foundry::git::{GitManager, Rebase};
use crate::foundry::runner::session::{RunOutcome, WorkerRunner, WorkerSpec};
use crate::foundry::runner::{AgentRunner, RunStatus};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// How long shutdown waits for stopped runs to end.
const STOP_WAIT: Duration = Duration::from_secs(30);
const MAX_DETAIL_CHARS: usize = 4000;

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
    /// When false, only Orchestrator-spawned/dispatched slots are started; queued tasks are not auto-claimed.
    pub auto_assign: bool,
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

/// Finds a coder for `task`, as [`claim_slot`] does.
pub async fn claim_coder_slot<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
) -> Result<Option<u32>, OrchestratorError> {
    claim_slot(repo, task, SlotRole::Coder).await
}

/// Finds an agent with `role` for `task` and marks it working on it: see
/// [`staff`]. `None` when the task has to wait for another agent to finish.
pub async fn claim_slot<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
    role: SlotRole,
) -> Result<Option<u32>, OrchestratorError> {
    Ok(staff(repo, task, role).await?.map(|slot| slot.slot_index))
}

/// Gives a slot back when it still holds `task`.
pub async fn release_slot<D: FoundryDb>(
    repo: &Repo<D>,
    index: u32,
    task: &str,
) -> Result<(), OrchestratorError> {
    let slot_id = match repo
        .get::<AgentSlot>(&format!("slot-{index}"))
        .await
        .map_err(storage)?
    {
        Some(s) => s.id,
        None => match repo
            .list::<AgentSlot>()
            .await
            .map_err(storage)?
            .into_iter()
            .find(|s| s.slot_index == index)
        {
            Some(s) => s.id,
            None => return Ok(()),
        },
    };
    repo.update::<AgentSlot>(&slot_id, |slot| {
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

/// The last `max` characters of `text`.
pub(super) fn tail(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars[chars.len().saturating_sub(max)..].iter().collect()
}

/// Blocks the task on an `ESCALATED` question, and frees every slot it held. Returns
/// the question's id.
pub(super) async fn ask_the_user<D: FoundryDb>(
    repo: &Repo<D>,
    task: &TaskRecord,
    actor: Actor,
    reason: &str,
    detail: &str,
) -> Result<String, OrchestratorError> {
    let id = format!("question-{}", uuid::Uuid::new_v4().simple());
    let detail = tail(detail, MAX_DETAIL_CHARS);
    let mut prompt = format!("{} {}: {reason}.", task.code, task.title);
    if !detail.trim().is_empty() {
        prompt.push('\n');
        prompt.push_str(detail.trim());
    }
    repo.put(QuestionRecord {
        id: id.clone(),
        sprint: task.sprint.clone(),
        task: Some(task.id.clone()),
        kind: QuestionKind::Decision,
        prompt,
        options: vec!["Let the Foundry try again".into(), "Leave it to me".into()],
        answer: None,
        kb_checked_paths: Vec::new(),
        kb_vagueness_reason: None,
        status: QuestionStatus::Pending,
        actor,
        severity: Some(QuestionSeverity::Escalated),
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    })
    .await
    .map_err(storage)?;
    repo.update::<TaskRecord>(&task.id, |t| t.move_to(TaskStatus::BlockedUser))
        .await
        .map_err(storage)?;
    let held: Vec<AgentSlot> = repo.list().await.map_err(storage)?;
    for slot in held
        .iter()
        .filter(|s| s.current_task.as_deref() == Some(task.id.as_str()))
    {
        release_slot(repo, slot.slot_index, &task.id).await?;
    }
    Ok(id)
}

/// Asks the user about a coder whose run failed and writes the question, task
/// transition, slot releases, and audit entry in one atomic batch.
pub async fn report_failure<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
    why: &str,
) -> Result<(), OrchestratorError> {
    let Some(mut task) = repo.get::<TaskRecord>(task).await.map_err(storage)? else {
        return Ok(());
    };
    let question_id = format!("question-{}", uuid::Uuid::new_v4().simple());
    let detail = tail(why, MAX_DETAIL_CHARS);
    let safe_detail = crate::factory::redact::redact(
        detail.trim(),
        &crate::factory::redact::RedactContext::default(),
    )
    .into_string();
    let safe_why =
        crate::factory::redact::redact(why, &crate::factory::redact::RedactContext::default())
            .into_string();
    let reason = "The coder did not finish";
    let mut prompt = format!("{} {}: {reason}.", task.code, task.title);
    if !safe_detail.is_empty() {
        prompt.push('\n');
        prompt.push_str(&safe_detail);
    }
    let question = QuestionRecord {
        id: question_id.clone(),
        sprint: task.sprint.clone(),
        task: Some(task.id.clone()),
        kind: QuestionKind::Decision,
        prompt,
        options: vec!["Let the Foundry try again".into(), "Leave it to me".into()],
        answer: None,
        kb_checked_paths: Vec::new(),
        kb_vagueness_reason: None,
        status: QuestionStatus::Pending,
        actor: system(),
        severity: Some(QuestionSeverity::Escalated),
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    };
    let task_id = task.id.clone();
    // A merged task needs no answer: only its slot is given back.
    let asks = task.status != TaskStatus::Merged;
    let mut writes = Vec::new();
    if asks {
        task.status = TaskStatus::BlockedUser;
        writes.push(repo.upsert_write(question).map_err(storage)?);
        writes.push(repo.upsert_write(task).map_err(storage)?);
    }
    let held: Vec<AgentSlot> = repo.list().await.map_err(storage)?;
    for mut slot in held
        .into_iter()
        .filter(|s| s.current_task.as_deref() == Some(task_id.as_str()))
    {
        slot.status = SlotStatus::IdlePub;
        slot.current_task = None;
        slot.last_task = Some(task_id.clone());
        writes.push(repo.upsert_write(slot).map_err(storage)?);
    }
    let at = repo.now();
    let audit = AuditRecord {
        id: format!("{at:020.3}-{}", uuid::Uuid::new_v4()),
        at,
        actor: system(),
        action: "supervisor.run_failed".to_string(),
        subject: task_id,
        details: json!({ "failure": safe_why, "question": asks.then_some(question_id) }),
    };
    writes.push(repo.upsert_write(audit).map_err(storage)?);
    repo.db().apply(writes).await.map_err(storage)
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
        self.open_roster().await?;
        let mut runs = Runs::new();
        // The sprint the runs in flight belong to.
        let mut running = None;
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
            let mut dispatching = self.workers.dispatching.lock().await;
            let dispatched = self.dispatch(&mut runs, &mut running).await;
            *dispatching = runs.len();
            drop(dispatching);
            if let Err(error) = dispatched {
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

    /// Stores the agent limit for the Guildmaster's tools, which run in another
    /// process, and starts the idle agents' ten minutes over.
    async fn open_roster(&self) -> Result<(), OrchestratorError> {
        self.repo.factory_state().await.map_err(storage)?;
        self.repo
            .update::<FactoryState>(FACTORY_STATE_ID, |state| {
                state.max_workers = self.config.max_workers;
            })
            .await
            .map_err(storage)?;
        idle::restart_idle_clock(&self.repo).await
    }

    /// Starts the next ready task when a sprint or a hotfix is executing and a
    /// coder is free. A hotfix first stops what is left of the interrupted sprint,
    /// such as a delivery waiting for CI.
    async fn dispatch(
        &self,
        runs: &mut Runs,
        running: &mut Option<String>,
    ) -> Result<(), OrchestratorError> {
        idle::sweep(&self.repo).await?;
        let state = self.repo.factory_state().await.map_err(storage)?;
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        let despawned: Vec<u32> = slots
            .iter()
            .filter(|s| s.status == SlotStatus::TerminatedQuarters && s.last_task.is_some())
            .map(|s| s.slot_index)
            .collect();
        if !despawned.is_empty() {
            self.workers.checkpoint_slots(&despawned).await;
            let active_tasks: std::collections::HashSet<&str> = slots
                .iter()
                .filter(|s| s.status != SlotStatus::TerminatedQuarters)
                .filter_map(|s| s.current_task.as_deref())
                .collect();
            for slot in slots.iter().filter(|s| despawned.contains(&s.slot_index)) {
                let Some(task_id) = slot.last_task.as_deref() else {
                    continue;
                };
                if active_tasks.contains(task_id) {
                    continue;
                }
                let _ = self
                    .repo
                    .update::<TaskRecord>(task_id, |t| {
                        if t.status == TaskStatus::Coding {
                            t.status = TaskStatus::Queued;
                        }
                    })
                    .await;
            }
        }
        let preempted =
            state.status == FactoryStatus::HotfixPreempt && *running != state.current_sprint;
        // Cancelled from another dashboard: the runs in flight have no sprint left.
        let ended = state.status == FactoryStatus::Idle && running.is_some();
        if ended && !runs.is_empty() {
            // Their slots are already freed, so stop whatever this process runs.
            self.workers.checkpoint_all().await;
        }
        if (state.paused || preempted || ended) && !runs.is_empty() {
            return self.pause(runs).await;
        }
        if state.paused {
            return Ok(());
        }
        self.dispatch_spawned_slots(
            &slots,
            state.status,
            state.current_sprint.as_deref(),
            runs,
            running,
        )
        .await?;
        if !self.config.auto_assign || runs.len() >= self.config.coders {
            return Ok(());
        }
        let (FactoryStatus::ExecutingSprint | FactoryStatus::HotfixPreempt, Some(sprint)) =
            (state.status, state.current_sprint)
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
            self.launch_task(&sprint, &task, slot, runs, running)
                .await?;
        }
        Ok(())
    }

    async fn launch_task(
        &self,
        sprint: &str,
        task: &TaskRecord,
        slot: u32,
        runs: &mut Runs,
        running: &mut Option<String>,
    ) -> Result<(), OrchestratorError> {
        let cut = match self.cut(sprint, task).await {
            Ok(worktree) => self
                .rebase_after_hotfix(&task.id, &worktree)
                .await
                .map(|brief| (worktree, brief)),
            Err(error) => Err(error),
        };
        match cut {
            Ok((worktree, brief)) => {
                *running = Some(sprint.to_string());
                self.start(runs, task.id.clone(), slot, worktree, brief);
            }
            Err(error) => self.refuse(&task.id, slot, error).await?,
        }
        Ok(())
    }

    async fn dispatch_spawned_slots(
        &self,
        slots: &[AgentSlot],
        state_status: FactoryStatus,
        current_sprint: Option<&str>,
        runs: &mut Runs,
        running: &mut Option<String>,
    ) -> Result<(), OrchestratorError> {
        if !matches!(
            state_status,
            FactoryStatus::ExecutingSprint | FactoryStatus::HotfixPreempt
        ) {
            return Ok(());
        }
        let cap = self
            .config
            .coders
            .min((self.config.max_workers as usize).max(1));
        if runs.len() >= cap {
            return Ok(());
        }
        let all_tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        let mut active_paths: Vec<Vec<String>> = all_tasks
            .iter()
            .filter(|t| {
                matches!(
                    t.status,
                    TaskStatus::Coding
                        | TaskStatus::PrOpen
                        | TaskStatus::InReview
                        | TaskStatus::Remediating
                        | TaskStatus::WaitingCi
                )
            })
            .map(|t| t.owned_paths.clone())
            .collect();
        for slot in slots {
            if runs.len() >= cap {
                break;
            }
            if slot.status != SlotStatus::WakingUp {
                continue;
            }
            let Some(task_id) = slot.current_task.clone() else {
                continue;
            };
            let Some(task) = self
                .repo
                .get::<TaskRecord>(&task_id)
                .await
                .map_err(storage)?
            else {
                continue;
            };
            if task.status != TaskStatus::Queued {
                continue;
            }
            if state_status == FactoryStatus::HotfixPreempt
                && task.sprint.as_deref() != current_sprint
            {
                continue;
            }
            let overlaps = active_paths.iter().any(|existing| {
                existing.is_empty()
                    || task.owned_paths.is_empty()
                    || existing.iter().any(|a| {
                        task.owned_paths
                            .iter()
                            .any(|b| super::scheduler::paths_overlap(a, b))
                    })
            });
            if overlaps {
                continue;
            }
            let sprint = task
                .sprint
                .clone()
                .or_else(|| current_sprint.map(ToString::to_string))
                .unwrap_or_else(|| "adhoc".to_string());
            let mut claimed = false;
            self.repo
                .update::<AgentSlot>(&slot.id, |s| {
                    if s.status == SlotStatus::WakingUp {
                        s.status = SlotStatus::Working;
                        claimed = true;
                    }
                })
                .await
                .map_err(storage)?;
            if !claimed {
                continue;
            }
            active_paths.push(task.owned_paths.clone());
            self.launch_task(&sprint, &task, slot.slot_index, runs, running)
                .await?;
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
                record.move_to(TaskStatus::Coding);
                record.worktree_path = Some(path);
                record.branch_name = Some(branch);
            })
            .await
            .map_err(storage)?;
        Ok(worktree)
    }

    /// Puts a task a hotfix paused on top of the base branch as it is now. A
    /// branch that is already pushed stays as it is, since pushes are never forced.
    /// Returns what to tell the coder when the rebase conflicts.
    async fn rebase_after_hotfix(
        &self,
        task: &str,
        worktree: &Worktree,
    ) -> Result<Option<String>, OrchestratorError> {
        let due = self.repo.factory_state().await.map_err(storage)?.rebase_due;
        if !due.iter().any(|id| id == task) {
            return Ok(None);
        }
        let pulls: Vec<PullRequestRecord> = self.repo.list().await.map_err(storage)?;
        let pushed = pulls
            .iter()
            .any(|p| p.state == PrState::Open && p.head_branch == worktree.branch);
        let mut brief = None;
        if !pushed {
            let (git, path, base) = (
                self.git.clone(),
                worktree.path.clone(),
                self.config.base_branch.clone(),
            );
            let rebase = tokio::task::spawn_blocking(move || {
                git.checkpoint(&path, CHECKPOINT_MESSAGE)?;
                git.rebase_onto(&path, &base)
            })
            .await
            .map_err(|e| OrchestratorError::Git(e.to_string()))??;
            if let Rebase::Conflicts { files } = rebase {
                brief = Some(format!(
                    "A hotfix changed {base}. Rebasing this branch onto {base} conflicts in: {}. \
                     Rebase onto {base} and resolve the conflicts, keeping both changes.",
                    files.join(", "),
                    base = self.config.base_branch,
                ));
            }
        }
        self.repo
            .update::<FactoryState>(FACTORY_STATE_ID, |state| {
                state.rebase_due.retain(|id| id != task);
            })
            .await
            .map_err(storage)?;
        Ok(brief)
    }

    fn start(
        &self,
        runs: &mut Runs,
        task: String,
        slot: u32,
        worktree: Worktree,
        brief: Option<String>,
    ) {
        let (workers, repo) = (self.workers.clone(), self.repo.clone());
        let (delivery, kb) = (self.delivery.clone(), self.kb.clone());
        runs.spawn(async move {
            let spec = WorkerSpec {
                slot,
                task: task.clone(),
                worktree: worktree.path.clone(),
                read_only: false,
                answers: answers_for(&repo, &task).await.unwrap_or_default(),
                brief,
                review_base: None,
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
            // A worker that saved its work for a hotfix is not finished: its task
            // is not delivered.
            let paused = repo.list::<AgentSlot>().await.is_ok_and(|slots| {
                slots
                    .iter()
                    .any(|s| s.slot_index == slot && s.status == SlotStatus::PausedHotfix)
            });
            let failure = match &outcome {
                Err(why) => Some(why.as_str()),
                Ok(run) if run.status == RunStatus::Failed && question.is_none() => {
                    Some(run.failure.as_deref().unwrap_or("The run failed."))
                }
                Ok(_) => None,
            };
            if let Some(why) = failure
                && !paused
                && let Err(err) = report_failure(&repo, &task, why).await
            {
                let _ = repo
                    .audit(
                        system(),
                        "supervisor.report_failure_error",
                        &task,
                        json!({ "error": err.to_string(), "failure": why }),
                    )
                    .await;
            }
            let delivery = match delivery {
                Some(delivery) if succeeded && !paused => {
                    Some(delivery.deliver(&task, slot, &worktree).await)
                }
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
            .update::<TaskRecord>(task, |record| record.move_to(TaskStatus::Failed))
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
