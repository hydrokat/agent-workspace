//! Startup recovery, run by the process that owns the store before any worker is
//! dispatched. The process that ran before is gone, so every claim it left is
//! stale: slots are freed, runs it started are closed, tasks it was working on go
//! back to the queue, and the worktrees on disk are reconciled with the tasks.
//!
//! Recovery never signals a process. An orphaned sidecar stops by itself when its
//! stdin closes with its host, and a recorded PID may since belong to anything.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use sha2::{Digest, Sha256};

use super::scheduler::task_slug;
use super::state_machine::OrchestratorError;
use super::supervisor::release_slot;
use crate::foundry::git::GitManager;
use crate::foundry::git::worktrees::GitRunner;
use crate::foundry::runner::{RunStatus, STARTED};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

const CHECKPOINT: &str = "foundry: checkpoint after a restart";
pub const KEEP: &str = "Keep it for now";
pub const REMOVED: &str = "I removed it";

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub slots_cleared: Vec<String>,
    /// `(run, status)` for each run the last process left `STARTED`.
    pub runs_closed: Vec<(String, String)>,
    pub tasks_requeued: Vec<String>,
    pub worktrees_removed: Vec<PathBuf>,
    /// Worktrees found at a task's path that the task had not recorded.
    pub worktrees_adopted: Vec<PathBuf>,
    /// Orphaned worktrees with work in them: checkpointed, kept, and asked about.
    pub worktrees_kept: Vec<PathBuf>,
    /// Links found among the worktrees, never followed.
    pub refused: Vec<PathBuf>,
    pub questions: Vec<String>,
}

/// A task the last process was working on: coding it or taking it to review and CI.
fn in_flight(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Coding
            | TaskStatus::PrOpen
            | TaskStatus::InReview
            | TaskStatus::Remediating
            | TaskStatus::WaitingCi
    )
}

pub struct Recovery<D: FoundryDb, G: GitRunner + 'static> {
    repo: Repo<D>,
    git: Arc<GitManager<G>>,
}

impl<D: FoundryDb, G: GitRunner + 'static> Recovery<D, G> {
    pub fn new(repo: Repo<D>, git: Arc<GitManager<G>>) -> Self {
        Self { repo, git }
    }

    fn system() -> Actor {
        Actor {
            kind: ActorKind::System,
            id: "recovery".to_string(),
        }
    }

    async fn audit(
        &self,
        action: &str,
        subject: &str,
        detail: serde_json::Value,
    ) -> Result<(), OrchestratorError> {
        self.repo
            .audit(Self::system(), action, subject, detail)
            .await
            .map_err(storage)
    }

    async fn git<T: Send + 'static>(
        &self,
        op: impl FnOnce(&GitManager<G>) -> Result<T, OrchestratorError> + Send + 'static,
    ) -> Result<T, OrchestratorError> {
        let git = self.git.clone();
        tokio::task::spawn_blocking(move || op(&git))
            .await
            .map_err(|e| OrchestratorError::Git(e.to_string()))?
    }

    /// Puts the tasks in flight back in the queue and frees their slots, after a
    /// pause has stopped their runs.
    pub async fn requeue_in_flight(&self) -> Result<Vec<String>, OrchestratorError> {
        let mut report = RecoveryReport::default();
        self.requeue_tasks(&mut report).await?;
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        for slot in slots {
            if let Some(task) = slot.current_task
                && report.tasks_requeued.contains(&task)
            {
                release_slot(&self.repo, slot.slot_index, &task).await?;
            }
        }
        Ok(report.tasks_requeued)
    }

    pub async fn run(&self) -> Result<RecoveryReport, OrchestratorError> {
        let mut report = RecoveryReport::default();
        self.clear_slots(&mut report).await?;
        let worked = self.reconcile_worktrees(&mut report).await?;
        self.close_runs(&worked, &mut report).await?;
        self.requeue_tasks(&mut report).await?;
        self.audit(
            "recovery.done",
            "factory",
            json!({
                "slots": report.slots_cleared.len(),
                "runs": report.runs_closed.len(),
                "tasks": report.tasks_requeued,
                "removed": report.worktrees_removed.len(),
                "adopted": report.worktrees_adopted.len(),
                "kept": report.worktrees_kept.len(),
                "refused": report.refused.len(),
            }),
        )
        .await?;
        Ok(report)
    }

    /// Frees every slot the last process held. Its PID is recorded in the audit
    /// row and nothing else is done with it.
    async fn clear_slots(&self, report: &mut RecoveryReport) -> Result<(), OrchestratorError> {
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        for slot in slots {
            let busy = slot.current_task.is_some()
                || slot.pid.is_some()
                || !matches!(
                    slot.status,
                    SlotStatus::IdlePub | SlotStatus::TerminatedQuarters
                );
            if !busy {
                continue;
            }
            let (pid, task) = (slot.pid, slot.current_task.clone());
            self.repo
                .update::<AgentSlot>(&slot.id, |s| {
                    if s.current_task.is_some() {
                        s.last_task = s.current_task.take();
                    }
                    s.pid = None;
                    if s.status != SlotStatus::TerminatedQuarters {
                        s.status = SlotStatus::IdlePub;
                    }
                })
                .await
                .map_err(storage)?;
            self.audit(
                "recovery.slot_cleared",
                &slot.id,
                json!({ "pid": pid, "task": task }),
            )
            .await?;
            report.slots_cleared.push(slot.id);
        }
        Ok(())
    }

    /// Reconciles the worktrees on disk with the tasks, and returns the tasks
    /// whose worktree holds work.
    async fn reconcile_worktrees(
        &self,
        report: &mut RecoveryReport,
    ) -> Result<BTreeSet<String>, OrchestratorError> {
        let (dirs, links) = self.git(|g| g.worktree_dirs()).await?;
        for link in links {
            self.audit(
                "recovery.worktree_refused",
                &link.display().to_string(),
                json!({ "reason": "not a Foundry worktree" }),
            )
            .await?;
            report.refused.push(link);
        }
        let tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        let recorded: BTreeMap<PathBuf, String> = tasks
            .iter()
            .filter_map(|t| {
                let path = std::fs::canonicalize(t.worktree_path.as_deref()?).ok()?;
                Some((path, t.id.clone()))
            })
            .collect();
        let mut derived: BTreeMap<PathBuf, (String, String)> = BTreeMap::new();
        for task in tasks
            .iter()
            .filter(|t| !t.status.is_finished() && t.status != TaskStatus::Failed)
        {
            let Some(sprint) = task.sprint.clone() else {
                continue;
            };
            let slug = task_slug(task);
            let path = self.git(move |g| g.coding_path(&sprint, &slug)).await;
            if let Ok(path) = path {
                derived.insert(path, (task.id.clone(), task.code.clone()));
            }
        }

        let mut worked = BTreeSet::new();
        for dir in dirs {
            let probe = dir.clone();
            if self.git(move |g| g.is_review(&probe)).await? {
                self.remove(&dir, "a review checkout", report).await?;
                continue;
            }
            if let Some(task) = recorded.get(&dir) {
                if self.checkpoint(&dir).await? {
                    worked.insert(task.clone());
                }
                continue;
            }
            if let Some((task, _)) = derived.get(&dir) {
                let probe = dir.clone();
                let branch = self.git(move |g| g.checked_out(&probe)).await?;
                let path = dir.display().to_string();
                self.repo
                    .update::<TaskRecord>(task, |t| {
                        t.worktree_path = Some(path.clone());
                        if branch.is_some() {
                            t.branch_name = branch.clone();
                        }
                    })
                    .await
                    .map_err(storage)?;
                if self.checkpoint(&dir).await? {
                    worked.insert(task.clone());
                }
                self.audit(
                    "recovery.worktree_adopted",
                    task,
                    json!({ "path": path, "branch": branch }),
                )
                .await?;
                report.worktrees_adopted.push(dir);
                continue;
            }
            self.orphan(&dir, report).await?;
        }
        self.git(|g| g.prune()).await?;
        Ok(worked)
    }

    /// Commits what a worktree holds; whether it holds work: that commit, or
    /// commits of its own already.
    async fn checkpoint(&self, dir: &Path) -> Result<bool, OrchestratorError> {
        let probe = dir.to_path_buf();
        let committed = self.git(move |g| g.checkpoint(&probe, CHECKPOINT)).await?;
        if let Some(head) = &committed {
            self.audit(
                "recovery.checkpoint",
                &dir.display().to_string(),
                json!({ "commit_sha": head }),
            )
            .await?;
        }
        Ok(committed.is_some())
    }

    async fn remove(
        &self,
        dir: &Path,
        why: &str,
        report: &mut RecoveryReport,
    ) -> Result<(), OrchestratorError> {
        let probe = dir.to_path_buf();
        self.git(move |g| g.remove(&probe)).await?;
        self.audit(
            "recovery.worktree_removed",
            &dir.display().to_string(),
            json!({ "reason": why }),
        )
        .await?;
        report.worktrees_removed.push(dir.to_path_buf());
        Ok(())
    }

    /// A worktree no task claims: removed when clean, otherwise checkpointed on
    /// its branch, kept, and named in a question.
    async fn orphan(
        &self,
        dir: &Path,
        report: &mut RecoveryReport,
    ) -> Result<(), OrchestratorError> {
        let probe = dir.to_path_buf();
        if self.git(move |g| g.is_clean(&probe)).await? {
            return self
                .remove(dir, "an orphaned worktree with nothing in it", report)
                .await;
        }
        let probe = dir.to_path_buf();
        let branch = self.git(move |g| g.checked_out(&probe)).await?;
        self.checkpoint(dir).await?;
        let digest = Sha256::digest(dir.display().to_string().as_bytes());
        let id = format!(
            "question-recovery-{}",
            digest
                .iter()
                .take(8)
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let where_ = branch
            .as_deref()
            .map_or("a detached checkout".to_string(), |b| format!("branch {b}"));
        self.repo
            .put(QuestionRecord {
                id: id.clone(),
                sprint: None,
                task: None,
                kind: QuestionKind::Decision,
                prompt: format!(
                    "After a restart, {} had uncommitted work that no task owns. It was committed on {where_} and kept. Remove it with `git worktree remove` when you no longer need it: cleanup waits until it is gone.",
                    dir.display()
                ),
                options: vec![REMOVED.to_string(), KEEP.to_string()],
                answer: None,
                kb_checked_paths: Vec::new(),
                kb_vagueness_reason: None,
                status: QuestionStatus::Pending,
                actor: Self::system(),
                severity: Some(QuestionSeverity::Escalated),
                progress_pct: 0,
                resolved_at: None,
                repo_id: None,
                room_id: None,
                priority: None,
            })
            .await
            .map_err(storage)?;
        self.audit(
            "recovery.worktree_kept",
            &dir.display().to_string(),
            json!({ "branch": branch, "question": id }),
        )
        .await?;
        report.worktrees_kept.push(dir.to_path_buf());
        report.questions.push(id);
        Ok(())
    }

    /// Closes the runs the last process left `STARTED`: `PREEMPTED` when their
    /// task's worktree holds work to go on from, otherwise `FAILED`.
    async fn close_runs(
        &self,
        worked: &BTreeSet<String>,
        report: &mut RecoveryReport,
    ) -> Result<(), OrchestratorError> {
        let runs: Vec<WorkerRunRecord> = self.repo.list().await.map_err(storage)?;
        for run in runs.into_iter().filter(|r| r.status == STARTED) {
            let status = if worked.contains(&run.task) {
                RunStatus::Preempted
            } else {
                RunStatus::Failed
            }
            .as_str()
            .to_string();
            let closed = status.clone();
            self.repo
                .update::<WorkerRunRecord>(&run.id, |r| r.status = closed)
                .await
                .map_err(storage)?;
            self.audit(
                "recovery.run_closed",
                &run.id,
                json!({ "task": run.task, "status": status }),
            )
            .await?;
            report.runs_closed.push((run.id, status));
        }
        Ok(())
    }

    /// Puts back in the queue every task the last process was working on. A task
    /// keeps a worktree that is still there; one whose worktree is gone keeps its
    /// branch, and its worktree is opened again from it.
    async fn requeue_tasks(&self, report: &mut RecoveryReport) -> Result<(), OrchestratorError> {
        let tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        for task in tasks {
            let missing = task
                .worktree_path
                .as_deref()
                .is_some_and(|path| !Path::new(path).is_dir());
            if !(in_flight(task.status) || (missing && task.status == TaskStatus::Queued)) {
                continue;
            }
            let from = task.status;
            self.repo
                .update::<TaskRecord>(&task.id, |t| {
                    t.status = TaskStatus::Queued;
                    if missing {
                        t.worktree_path = None;
                    }
                })
                .await
                .map_err(storage)?;
            self.audit(
                "recovery.task_requeued",
                &task.id,
                json!({ "from": from, "worktree_missing": missing }),
            )
            .await?;
            report.tasks_requeued.push(task.id);
        }
        Ok(())
    }
}
