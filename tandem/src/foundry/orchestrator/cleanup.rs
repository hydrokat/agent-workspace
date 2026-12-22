//! The deterministic CLEANUP stage. Everything is checked before anything is deleted:
//! the phase and the actor, the delivery gate, and that every path and branch it will
//! touch belongs to Foundry. Then it removes worktrees and branches, prunes, purges
//! scratch files and old artifacts, and only a clean `git status` lets the phase move on.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::json;

use super::preempt::resume_hotfix;
use super::scheduler::task_slug;
use super::state_machine::{OrchestratorError, TransitionCommand};
use super::{Orchestrator, TransitionRequest};
use crate::factory::broker::git::{AllowedGitSubcommand, GitError};
use crate::foundry::git::refs::is_foundry_branch;
use crate::foundry::git::worktrees::{GitRunner, valid_ident};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

pub const ARTIFACT_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_REPORTED_LINES: usize = 20;
const REMOTE_GONE: &str = "remote ref does not exist";
const WAIVER: &str = "the cleanup waiver";

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

fn unsafe_path(path: &Path, why: &str) -> OrchestratorError {
    OrchestratorError::Unsafe(format!("{}: {why}", path.display()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupTarget {
    Sprint(String),
    Hotfix(String),
}

impl CleanupTarget {
    fn id(&self) -> &str {
        match self {
            Self::Sprint(id) | Self::Hotfix(id) => id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CleanupRequest {
    pub target: CleanupTarget,
    pub actor: Actor,
    /// Only the user may finish a cleanup whose PRs are not all merged or whose
    /// staging check has not passed.
    pub waive_gates: bool,
    /// When the current successful job started. Artifacts older than this go,
    /// as does anything at least seven days old.
    pub current_job_started_at: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryGate {
    pub prs_merged: bool,
    pub staging_ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CleanupReport {
    pub worktrees_removed: Vec<PathBuf>,
    pub local_branches_deleted: Vec<String>,
    pub remote_branches_deleted: Vec<String>,
    pub remote_failures: Vec<String>,
    pub artifacts_purged: usize,
    pub tmp_purged: usize,
}

struct Plan {
    worktrees: Vec<PathBuf>,
    branches: Vec<String>,
}

pub struct Cleaner<D: FoundryDb, G: GitRunner + 'static> {
    orchestrator: Arc<Orchestrator<D>>,
    repo: Repo<D>,
    git: Arc<G>,
    repo_path: PathBuf,
    factory_dir: PathBuf,
    clock: Clock,
}

impl<D: FoundryDb, G: GitRunner + 'static> Cleaner<D, G> {
    pub fn new(
        orchestrator: Arc<Orchestrator<D>>,
        repo: Repo<D>,
        git: G,
        repo_path: PathBuf,
        factory_dir: PathBuf,
        clock: Clock,
    ) -> Self {
        Self {
            orchestrator,
            repo,
            git: Arc::new(git),
            repo_path,
            factory_dir,
            clock,
        }
    }

    async fn git(
        &self,
        subcommand: AllowedGitSubcommand,
        args: Vec<String>,
    ) -> Result<String, GitError> {
        let (git, cwd) = (self.git.clone(), self.repo_path.clone());
        tokio::task::spawn_blocking(move || {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            git.run(subcommand, &args, &cwd)
        })
        .await
        .map_err(|e| GitError::Io(std::io::Error::other(e.to_string())))?
    }

    fn worktrees_root(&self) -> PathBuf {
        self.factory_dir.join("worktrees")
    }

    /// A recorded or derived worktree path that is a real directory directly under
    /// `.factory/worktrees`. `None` when it is already gone.
    fn contained_worktree(&self, path: &Path) -> Result<Option<PathBuf>, OrchestratorError> {
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(unsafe_path(path, "not an absolute path without `..`"));
        }
        let root = self.worktrees_root();
        let canonical_root = fs::canonicalize(&root)
            .map_err(|e| unsafe_path(&root, &format!("cannot be resolved: {e}")))?;
        if fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(unsafe_path(&root, "is a symlink"));
        }
        let parent = path.parent();
        if parent != Some(root.as_path()) && parent != Some(canonical_root.as_path()) {
            return Err(unsafe_path(path, "not directly inside .factory/worktrees"));
        }
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unsafe_path(path, &e.to_string())),
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(unsafe_path(path, "not a real directory"));
        }
        let canonical = fs::canonicalize(path).map_err(|e| unsafe_path(path, &e.to_string()))?;
        if canonical.parent() != Some(canonical_root.as_path()) {
            return Err(unsafe_path(path, "resolves outside .factory/worktrees"));
        }
        Ok(Some(canonical))
    }

    async fn plan(&self, target: &CleanupTarget) -> Result<Plan, OrchestratorError> {
        let id = target.id();
        let tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        let own_prefix = format!("foundry/sprint-{id}-");
        let mut branches = BTreeSet::new();
        let mut paths: Vec<PathBuf> = Vec::new();
        let root = self.worktrees_root();
        for task in tasks.iter().filter(|t| t.sprint.as_deref() == Some(id)) {
            let slug = task_slug(task);
            branches.insert(format!("{own_prefix}{slug}"));
            paths.push(root.join(format!("wt-sprint-{id}-task-{slug}")));
            if let Some(branch) = &task.branch_name {
                if !is_foundry_branch(branch) || !branch.starts_with(&own_prefix) {
                    return Err(OrchestratorError::Unsafe(format!(
                        "task {} names the branch {branch:?}, which is not one of this sprint's",
                        task.id
                    )));
                }
                branches.insert(branch.clone());
            }
            if let Some(path) = &task.worktree_path {
                paths.push(PathBuf::from(path));
            }
        }
        if matches!(target, CleanupTarget::Hotfix(_)) {
            branches.insert(format!("foundry/hotfix-{id}"));
            paths.push(root.join(format!("wt-hotfix-{id}")));
        }
        if let Some(bad) = branches.iter().find(|b| !is_foundry_branch(b)) {
            return Err(OrchestratorError::Unsafe(format!(
                "{bad:?} is not a Foundry branch"
            )));
        }
        let mut worktrees = BTreeSet::new();
        for path in &paths {
            if let Some(found) = self.contained_worktree(path)? {
                worktrees.insert(found);
            }
        }
        self.check_purgeable()?;
        Ok(Plan {
            worktrees: worktrees.into_iter().collect(),
            branches: branches.into_iter().collect(),
        })
    }

    fn purge_dirs(&self) -> [PathBuf; 2] {
        [
            self.factory_dir.join("tmp"),
            self.factory_dir.join("artifacts"),
        ]
    }

    /// Fails closed on a symlinked directory or entry before anything is deleted.
    fn check_purgeable(&self) -> Result<(), OrchestratorError> {
        for dir in self.purge_dirs() {
            entries(&dir)?;
        }
        Ok(())
    }

    /// Whether every PR of the target is merged and every staging check passed.
    pub async fn delivery_gate(
        &self,
        target: &CleanupTarget,
    ) -> Result<DeliveryGate, OrchestratorError> {
        let plan = self.plan(target).await?;
        let pulls: Vec<PullRequestRecord> = self.repo.list().await.map_err(storage)?;
        let ours: Vec<&PullRequestRecord> = pulls
            .iter()
            .filter(|pr| plan.branches.contains(&pr.head_branch))
            .collect();
        Ok(DeliveryGate {
            prs_merged: !ours.is_empty() && ours.iter().all(|pr| pr.state == PrState::Merged),
            staging_ok: !ours.is_empty()
                && ours.iter().all(|pr| {
                    pr.staging_status.eq_ignore_ascii_case("passed")
                        || pr.staging_status.eq_ignore_ascii_case("not_configured")
                }),
        })
    }

    pub async fn cleanup(
        &self,
        request: CleanupRequest,
    ) -> Result<(CleanupReport, FactoryState), OrchestratorError> {
        let CleanupRequest {
            target,
            actor,
            waive_gates,
            current_job_started_at,
        } = request;
        if waive_gates && actor.kind != ActorKind::User {
            return Err(OrchestratorError::UserOnlyGate { command: WAIVER });
        }
        valid_ident(target.id())?;
        let id = target.id().to_string();

        let state = self.repo.factory_state().await.map_err(storage)?;
        let ready = match &target {
            CleanupTarget::Sprint(id) => {
                state.status == FactoryStatus::Cleanup
                    && state.current_sprint.as_deref() == Some(id.as_str())
            }
            CleanupTarget::Hotfix(id) => {
                state.status == FactoryStatus::HotfixPreempt
                    && state
                        .preempt_stack
                        .last()
                        .is_some_and(|frame| frame.hotfix_id.as_deref() == Some(id.as_str()))
            }
        };
        if !ready {
            return Err(OrchestratorError::NotReady(format!(
                "{id} is not what the factory is cleaning up"
            )));
        }
        let finishing = match target {
            CleanupTarget::Sprint(_) => TransitionCommand::CleanupFinished { tree_clean: true },
            CleanupTarget::Hotfix(_) => TransitionCommand::HotfixCompleted,
        };
        self.orchestrator.check(&finishing, &actor).await?;

        let plan = self.plan(&target).await?;
        let gate = self.delivery_gate(&target).await?;
        if !(gate.prs_merged && gate.staging_ok) {
            if !waive_gates {
                return Err(OrchestratorError::PreconditionFailed(
                    "every pull request must be merged and staging must have passed",
                ));
            }
            self.repo
                .audit(
                    actor.clone(),
                    "orchestrator.cleanup_waiver",
                    &id,
                    json!({ "prs_merged": gate.prs_merged, "staging_ok": gate.staging_ok }),
                )
                .await
                .map_err(storage)?;
        }

        let mut report = CleanupReport::default();
        self.remove_worktrees(&plan, &mut report).await?;
        self.delete_branches(&plan, &mut report).await?;
        self.git(AllowedGitSubcommand::Worktree, vec!["prune".into()])
            .await
            .map_err(git_error)?;
        let now = (self.clock)();
        let [tmp, artifacts] = self.purge_dirs();
        report.tmp_purged = purge(&tmp, now, None, true)?;
        report.artifacts_purged = purge(&artifacts, now, current_job_started_at, false)?;

        let porcelain = self
            .git(AllowedGitSubcommand::Status, vec!["--porcelain".into()])
            .await
            .map_err(git_error)?;
        if !porcelain.trim().is_empty() {
            let lines: Vec<&str> = porcelain.lines().take(MAX_REPORTED_LINES).collect();
            self.repo
                .audit(
                    actor,
                    "orchestrator.cleanup_blocked",
                    &id,
                    json!({ "porcelain": lines }),
                )
                .await
                .map_err(storage)?;
            return Err(OrchestratorError::Git(format!(
                "the working tree is not clean after cleanup:\n{}",
                lines.join("\n")
            )));
        }

        self.repo
            .audit(
                actor.clone(),
                "orchestrator.cleanup",
                &id,
                json!({
                    "sprint": id,
                    "worktrees": report.worktrees_removed.len(),
                    "local_branches": report.local_branches_deleted,
                    "remote_branches": report.remote_branches_deleted,
                    "remote_failures": report.remote_failures,
                    "artifacts_purged": report.artifacts_purged,
                    "tmp_purged": report.tmp_purged,
                }),
            )
            .await
            .map_err(storage)?;
        let state = match target {
            CleanupTarget::Sprint(_) => {
                self.orchestrator
                    .apply(TransitionRequest {
                        command: finishing,
                        actor,
                        correlation_id: Some(id),
                    })
                    .await?
            }
            CleanupTarget::Hotfix(_) => {
                resume_hotfix(&self.orchestrator, &self.repo, actor).await?
            }
        };
        Ok((report, state))
    }

    async fn remove_worktrees(
        &self,
        plan: &Plan,
        report: &mut CleanupReport,
    ) -> Result<(), OrchestratorError> {
        for path in &plan.worktrees {
            let arg = path
                .to_str()
                .ok_or_else(|| unsafe_path(path, "not UTF-8"))?
                .to_string();
            self.git(
                AllowedGitSubcommand::Worktree,
                vec!["remove".into(), "--force".into(), "--".into(), arg],
            )
            .await
            .map_err(git_error)?;
            report.worktrees_removed.push(path.clone());
        }
        Ok(())
    }

    async fn delete_branches(
        &self,
        plan: &Plan,
        report: &mut CleanupReport,
    ) -> Result<(), OrchestratorError> {
        for branch in &plan.branches {
            let listed = self
                .git(
                    AllowedGitSubcommand::Branch,
                    vec![
                        "--format=%(refname:short)".into(),
                        "--list".into(),
                        branch.clone(),
                    ],
                )
                .await
                .map_err(git_error)?;
            if listed.trim() == branch {
                self.git(
                    AllowedGitSubcommand::Branch,
                    vec!["-D".into(), "--".into(), branch.clone()],
                )
                .await
                .map_err(git_error)?;
                report.local_branches_deleted.push(branch.clone());
            }
        }
        let remotes = self
            .git(AllowedGitSubcommand::Remote, Vec::new())
            .await
            .map_err(git_error)?;
        if !remotes.lines().any(|line| line.trim() == "origin") {
            return Ok(());
        }
        for branch in &plan.branches {
            let deleted = self
                .git(
                    AllowedGitSubcommand::Push,
                    vec![
                        "origin".into(),
                        "--delete".into(),
                        "--".into(),
                        branch.clone(),
                    ],
                )
                .await;
            match deleted {
                Ok(_) => report.remote_branches_deleted.push(branch.clone()),
                Err(GitError::Failed { stderr, .. }) if stderr.contains(REMOTE_GONE) => {}
                Err(error) => report.remote_failures.push(format!("{branch}: {error}")),
            }
        }
        Ok(())
    }
}

fn git_error(error: GitError) -> OrchestratorError {
    OrchestratorError::Git(error.to_string())
}

/// The direct children of `dir` with their modification time, refusing a symlinked
/// directory or entry. A directory that does not exist has none.
fn entries(dir: &Path) -> Result<Vec<(PathBuf, f64)>, OrchestratorError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unsafe_path(dir, &e.to_string())),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(unsafe_path(dir, "not a real directory"));
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| unsafe_path(dir, &e.to_string()))? {
        let path = entry.map_err(|e| unsafe_path(dir, &e.to_string()))?.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| unsafe_path(&path, &e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(unsafe_path(&path, "is a symlink"));
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        found.push((path, modified));
    }
    Ok(found)
}

/// Deletes the children of `dir`: all of them when `everything`, otherwise those at
/// least seven days old or older than `newer_than`.
fn purge(
    dir: &Path,
    now: f64,
    newer_than: Option<f64>,
    everything: bool,
) -> Result<usize, OrchestratorError> {
    let mut purged = 0;
    for (path, modified) in entries(dir)? {
        let stale = now - modified >= ARTIFACT_MAX_AGE.as_secs_f64()
            || newer_than.is_some_and(|started| modified < started);
        if !(everything || stale) {
            continue;
        }
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        removed.map_err(|e| unsafe_path(&path, &e.to_string()))?;
        purged += 1;
    }
    Ok(purged)
}
