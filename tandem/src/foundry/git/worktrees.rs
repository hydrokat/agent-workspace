//! Ephemeral git worktrees, one per task, under `.factory/worktrees/`.
//! Names and refs are checked before git is spawned, and git only ever gets argv.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::factory::broker::git::{AllowedGitSubcommand, GitError, run_git};
use crate::foundry::orchestrator::state_machine::OrchestratorError;

const GIT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_IDENT_LEN: usize = 32;
const MAX_REF_LEN: usize = 100;

/// Runs git for the manager; tests substitute a recorder.
pub trait GitRunner: Send + Sync {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError>;
}

pub struct SystemGit;

impl GitRunner for SystemGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError> {
        run_git(subcommand, args, cwd, GIT_TIMEOUT)
    }
}

/// `^[a-z0-9][a-z0-9-]{0,31}$`
pub fn valid_ident(ident: &str) -> Result<(), OrchestratorError> {
    let first = ident
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest = ident
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ident.len() > MAX_IDENT_LEN || !first || !rest {
        return Err(OrchestratorError::InvalidId(ident.to_string()));
    }
    Ok(())
}

/// A branch or ref name that cannot be read as an option or leave the repository.
pub fn valid_ref(name: &str) -> Result<(), OrchestratorError> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-');
    let bad = name.is_empty()
        || name.len() > MAX_REF_LEN
        || name.starts_with(['-', '/', '.'])
        || name.ends_with(['/', '.'])
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || !name.chars().all(allowed);
    if bad {
        return Err(OrchestratorError::InvalidId(name.to_string()));
    }
    Ok(())
}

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
