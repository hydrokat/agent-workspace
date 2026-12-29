//! Ephemeral git worktrees, one per task, under `.factory/worktrees/`.
//! Names and refs are checked before git is spawned, and git only ever gets argv.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::factory::broker::git::{AllowedGitSubcommand, GitError, run_git_with_config};
use crate::foundry::orchestrator::state_machine::OrchestratorError;

const GIT_TIMEOUT: Duration = Duration::from_secs(15);
/// Adding, removing and pruning worktrees and deleting branches read the records of
/// every worktree, and fail on one that another git is still writing or removing.
static WORKTREE_RECORDS: Mutex<()> = Mutex::new(());

/// Runs git for the manager; tests substitute a recorder.
pub trait GitRunner: Send + Sync {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError>;
}

/// The host's git, with the repository's hooks, fsmonitor and local-file
/// transport turned off (see [`super::HARDENED_CONFIG`]).
pub struct SystemGit;

impl GitRunner for SystemGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError> {
        let _records = matches!(
            subcommand,
            AllowedGitSubcommand::Worktree | AllowedGitSubcommand::Branch
        )
        .then(|| {
            WORKTREE_RECORDS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        });
        run_git_with_config(super::HARDENED_CONFIG, subcommand, args, cwd, GIT_TIMEOUT)
    }
}

pub use super::refs::{valid_ident, valid_ref};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

pub struct WorktreeManager<G: GitRunner> {
    repo: PathBuf,
    factory_dir: PathBuf,
    git: G,
}

impl<G: GitRunner> WorktreeManager<G> {
    /// `repo` is the repository the worktrees are cut from; `factory_dir` is `.factory/`.
    pub fn new(repo: PathBuf, factory_dir: PathBuf, git: G) -> Self {
        Self {
            repo,
            factory_dir,
            git,
        }
    }

    fn worktrees_root(&self) -> Result<PathBuf, OrchestratorError> {
        let root = self.factory_dir.join("worktrees");
        let linked = fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink());
        if linked {
            return Err(OrchestratorError::Unsafe(format!(
                "{} is a symlink",
                root.display()
            )));
        }
        fs::canonicalize(&root)
            .map_err(|e| OrchestratorError::Unsafe(format!("{}: {e}", root.display())))
    }

    /// Cuts a new branch `foundry/sprint-<sprint>-<task>` from `base_ref` in a new
    /// worktree `wt-sprint-<sprint>-task-<task>`.
    pub fn create(
        &self,
        sprint: &str,
        task: &str,
        base_ref: &str,
    ) -> Result<Worktree, OrchestratorError> {
        valid_ident(sprint)?;
        valid_ident(task)?;
        valid_ref(base_ref)?;
        self.add(
            format!("wt-sprint-{sprint}-task-{task}"),
            format!("foundry/sprint-{sprint}-{task}"),
            base_ref,
        )
    }

    fn add(
        &self,
        name: String,
        branch: String,
        base_ref: &str,
    ) -> Result<Worktree, OrchestratorError> {
        let path = self.worktrees_root()?.join(name);
        if fs::symlink_metadata(&path).is_ok() {
            return Err(OrchestratorError::AlreadyExists(path.display().to_string()));
        }
        let path_arg = path
            .to_str()
            .ok_or_else(|| OrchestratorError::Unsafe("the worktree path is not UTF-8".into()))?;
        self.git
            .run(
                AllowedGitSubcommand::Worktree,
                &["add", "-b", &branch, "--", path_arg, base_ref],
                &self.repo,
            )
            .map_err(|e| OrchestratorError::Git(e.to_string()))?;
        Ok(Worktree { path, branch })
    }

    /// Cuts `foundry/hotfix-<id>` from `base_ref` in `wt-hotfix-<id>`.
    pub fn create_hotfix(&self, id: &str, base_ref: &str) -> Result<Worktree, OrchestratorError> {
        valid_ident(id)?;
        valid_ref(base_ref)?;
        self.add(
            format!("wt-hotfix-{id}"),
            format!("foundry/hotfix-{id}"),
            base_ref,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn only_one_git_at_a_time_touches_the_worktree_records() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (ended, end) = mpsc::channel();
        let held = WORKTREE_RECORDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let adding = std::thread::spawn(move || {
            let _ = SystemGit.run(AllowedGitSubcommand::Worktree, &["list"], here);
            ended.send(()).unwrap();
        });
        assert!(end.recv_timeout(Duration::from_secs(1)).is_err());
        let _ = SystemGit.run(AllowedGitSubcommand::RevParse, &["HEAD"], here);

        drop(held);
        end.recv_timeout(GIT_TIMEOUT).unwrap();
        adding.join().unwrap();
    }
}
