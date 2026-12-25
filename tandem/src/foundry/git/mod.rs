//! Git operations the Foundry performs on the target repository.
//!
//! [`GitManager`] owns them: coding worktrees under
//! `.factory/worktrees/coding/`, read-only review worktrees under
//! `.factory/worktrees/review/`, WIP checkpoints, rebase, removal and prune. Every
//! call is a fixed argv with a timeout, run with [`HARDENED_CONFIG`].

pub mod refs;
pub mod worktrees;

use std::fs;
use std::path::{Path, PathBuf};

use crate::factory::broker::git::AllowedGitSubcommand;
use crate::foundry::orchestrator::state_machine::OrchestratorError;
use refs::{coding_branch, hotfix_branch, is_foundry_branch, valid_ref};
use worktrees::{GitRunner, SystemGit, Worktree};

/// Settings that override the repository's own config on every Foundry git
/// call, so that a hook, an fsmonitor command or a local-file remote planted in
/// the repository never runs with the host's credentials.
pub const HARDENED_CONFIG: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "protocol.file.allow=never",
    "protocol.ext.allow=never",
];

const MAX_MESSAGE_CHARS: usize = 200;

/// How a rebase ended. A conflict is aborted, so the branch is as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rebase {
    Clean { head: String },
    Conflicts { files: Vec<String> },
}

pub struct GitManager<G: GitRunner = SystemGit> {
    repo: PathBuf,
    factory_dir: PathBuf,
    git: G,
}

impl<G: GitRunner> GitManager<G> {
    /// `repo` is the repository the worktrees are cut from; `factory_dir` is `.factory/`.
    pub fn new(repo: PathBuf, factory_dir: PathBuf, git: G) -> Self {
        Self {
            repo,
            factory_dir,
            git,
        }
    }

    fn git(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, OrchestratorError> {
        self.git
            .run(subcommand, args, cwd)
            .map_err(|e| OrchestratorError::Git(e.to_string()))
    }

    /// `.factory/worktrees/<kind>`, created when missing, never through a link.
    fn kind_root(&self, kind: &str) -> Result<PathBuf, OrchestratorError> {
        let root = self.factory_dir.join("worktrees");
        let dir = root.join(kind);
        for path in [&root, &dir] {
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(OrchestratorError::Unsafe(format!(
                    "{} is a symlink",
                    path.display()
                )));
            }
        }
        fs::create_dir_all(&dir)
            .and_then(|()| fs::canonicalize(&dir))
            .map_err(|e| OrchestratorError::Unsafe(format!("{}: {e}", dir.display())))
    }

    /// `path`, when it is one worktree directly under `coding/` or `review/`.
    fn inside(&self, path: &Path) -> Result<PathBuf, OrchestratorError> {
        let unsafe_path =
            || OrchestratorError::Unsafe(format!("{} is not a Foundry worktree", path.display()));
        if fs::symlink_metadata(path).map_or(true, |m| m.file_type().is_symlink()) {
            return Err(unsafe_path());
        }
        let real = fs::canonicalize(path).map_err(|_| unsafe_path())?;
        let mut ours = self.is_hotfix_checkout(&real);
        for kind in ["coding", "review"] {
            ours = ours || real.parent() == Some(self.kind_root(kind)?.as_path());
        }
        if ours && self.points_at_repo(&real) {
            return Ok(real);
        }
        Err(unsafe_path())
    }

    /// Whether `worktree/.git` still leads into the repository's own worktree
    /// records. An agent can write inside its worktree, and the host's git would
    /// otherwise follow a replaced pointer to config the agent chose.
    fn points_at_repo(&self, worktree: &Path) -> bool {
        let records = self
            .git(
                AllowedGitSubcommand::RevParse,
                &["--git-common-dir"],
                &self.repo,
            )
            .ok()
            .and_then(|common| {
                fs::canonicalize(self.repo.join(common.trim()).join("worktrees")).ok()
            });
        let record = gitdir_of(worktree).and_then(|dir| fs::canonicalize(dir).ok());
        matches!((record, records), (Some(record), Some(records)) if record.parent() == Some(records.as_path()))
    }

    /// The `wt-hotfix-<id>` checkout a hotfix is coded in, directly under the
    /// worktrees root.
    fn is_hotfix_checkout(&self, real: &Path) -> bool {
        let named = real
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("wt-hotfix-"));
        named
            && self
                .kind_root("coding")
                .is_ok_and(|coding| coding.parent() == real.parent())
    }

    fn add(&self, path: PathBuf, branch: &str, base: &str) -> Result<Worktree, OrchestratorError> {
        valid_ref(base)?;
        if fs::symlink_metadata(&path).is_ok() {
            return Err(OrchestratorError::AlreadyExists(path.display().to_string()));
        }
        self.git(
            AllowedGitSubcommand::Worktree,
            &["add", "-b", branch, "--", utf8(&path)?, base],
            &self.repo,
        )?;
        Ok(Worktree {
            path,
            branch: branch.to_string(),
        })
    }

    /// A worktree at `coding/<sprint>-<task>` on a new
    /// `foundry/sprint-<sprint>/<task>` branch cut from `base`.
    /// The repository worktrees are cut from.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The branch the repository has checked out; an error when it is detached.
    pub fn current_branch(&self) -> Result<String, OrchestratorError> {
        let name = self.git(
            AllowedGitSubcommand::SymbolicRef,
            &["--short", "HEAD"],
            &self.repo,
        )?;
        let name = name.trim().to_string();
        valid_ref(&name)?;
        Ok(name)
    }

    pub fn coding(
        &self,
        sprint: &str,
        task: &str,
        base: &str,
    ) -> Result<Worktree, OrchestratorError> {
        let branch = coding_branch(sprint, task)?;
        let path = self.kind_root("coding")?.join(format!("{sprint}-{task}"));
        self.add(path, &branch, base)
    }

    /// A worktree at `coding/hotfix-<hotfix>-<task>` on a new
    /// `foundry/hotfix-<hotfix>/<task>` branch cut from `base`.
    pub fn hotfix_coding(
        &self,
        hotfix: &str,
        task: &str,
        base: &str,
    ) -> Result<Worktree, OrchestratorError> {
        let branch = hotfix_branch(hotfix, task)?;
        let path = self
            .kind_root("coding")?
            .join(format!("hotfix-{hotfix}-{task}"));
        self.add(path, &branch, base)
    }

    /// A worktree at `review/pr-<pr>`, detached at `head`, for a reviewer that
    /// writes nothing. An older checkout of the same PR is replaced. The commit must
    /// already be in the repository: the Foundry never fetches here.
    pub fn review(&self, pr: u64, head: &str) -> Result<PathBuf, OrchestratorError> {
        let is_sha = matches!(head.len(), 40 | 64)
            && head
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if pr == 0 || !is_sha {
            return Err(OrchestratorError::InvalidId(format!("PR {pr} at {head}")));
        }
        let commit = format!("{head}^{{commit}}");
        self.git(
            AllowedGitSubcommand::RevParse,
            &["--verify", "--quiet", &commit],
            &self.repo,
        )
        .map_err(|_| OrchestratorError::NotReady(format!("{head} is not in the repository")))?;
        let path = self.kind_root("review")?.join(format!("pr-{pr}"));
        if fs::symlink_metadata(&path).is_ok() {
            self.remove(&path)?;
        }
        self.git(
            AllowedGitSubcommand::Worktree,
            &["add", "--detach", "--", utf8(&path)?, head],
            &self.repo,
        )?;
        Ok(path)
    }

    /// The coding worktree a task already has, for a task that runs again: it
    /// must be one of the Foundry's coding worktrees with `branch` checked out.
    pub fn existing(&self, path: &Path, branch: &str) -> Result<Worktree, OrchestratorError> {
        if !is_foundry_branch(branch) {
            return Err(OrchestratorError::InvalidId(format!(
                "{branch} is not a Foundry branch"
            )));
        }
        let wt = self.inside(path)?;
        if wt.parent() != Some(self.kind_root("coding")?.as_path()) && !self.is_hotfix_checkout(&wt)
        {
            return Err(OrchestratorError::Unsafe(format!(
                "{} is not a coding worktree",
                path.display()
            )));
        }
        let checked_out = self.git(AllowedGitSubcommand::SymbolicRef, &["--short", "HEAD"], &wt)?;
        if checked_out.trim() != branch {
            return Err(OrchestratorError::Unsafe(format!(
                "{} is not on {branch}",
                path.display()
            )));
        }
        Ok(Worktree {
            path: wt,
            branch: branch.to_string(),
        })
    }

    /// Where a sprint task's coding worktree is cut.
    pub fn coding_path(&self, sprint: &str, task: &str) -> Result<PathBuf, OrchestratorError> {
        coding_branch(sprint, task)?;
        Ok(self.kind_root("coding")?.join(format!("{sprint}-{task}")))
    }

    /// Puts back the coding worktree of a task whose folder is gone but whose
    /// `foundry/sprint-<sprint>/<task>` branch is still there.
    pub fn reopen(&self, sprint: &str, task: &str) -> Result<Worktree, OrchestratorError> {
        let branch = coding_branch(sprint, task)?;
        let path = self.coding_path(sprint, task)?;
        if fs::symlink_metadata(&path).is_ok() {
            return Err(OrchestratorError::AlreadyExists(path.display().to_string()));
        }
        let local = format!("refs/heads/{branch}");
        self.git(
            AllowedGitSubcommand::RevParse,
            &["--verify", "--quiet", &local],
            &self.repo,
        )
        .map_err(|_| OrchestratorError::NotReady(format!("{branch} does not exist")))?;
        self.prune()?;
        self.git(
            AllowedGitSubcommand::Worktree,
            &["add", "--", utf8(&path)?, &branch],
            &self.repo,
        )?;
        Ok(Worktree { path, branch })
    }

    /// The folders directly under `coding/` and `review/`, resolved, and apart
    /// the entries that are links, which are never followed.
    pub fn worktree_dirs(&self) -> Result<(Vec<PathBuf>, Vec<PathBuf>), OrchestratorError> {
        let (mut dirs, mut links) = (Vec::new(), Vec::new());
        for kind in ["coding", "review"] {
            let root = self.kind_root(kind)?;
            let entries = fs::read_dir(&root)
                .map_err(|e| OrchestratorError::Unsafe(format!("{}: {e}", root.display())))?;
            for entry in entries.flatten() {
                let path = entry.path();
                match fs::symlink_metadata(&path) {
                    Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                        match self.inside(&path) {
                            Ok(dir) => dirs.push(dir),
                            Err(_) => links.push(path),
                        }
                    }
                    _ => links.push(path),
                }
            }
        }
        dirs.sort();
        links.sort();
        Ok((dirs, links))
    }

    /// Whether `worktree` is a review checkout rather than a coding worktree.
    pub fn is_review(&self, worktree: &Path) -> Result<bool, OrchestratorError> {
        let wt = self.inside(worktree)?;
        Ok(wt.parent() == Some(self.kind_root("review")?.as_path()))
    }

    /// The branch `worktree` has checked out, or `None` when it is detached.
    pub fn checked_out(&self, worktree: &Path) -> Result<Option<String>, OrchestratorError> {
        let wt = self.inside(worktree)?;
        Ok(self
            .git(AllowedGitSubcommand::SymbolicRef, &["--short", "HEAD"], &wt)
            .ok()
            .map(|name| name.trim().to_string()))
    }

    /// The commit `worktree` is at.
    pub fn head(&self, worktree: &Path) -> Result<String, OrchestratorError> {
        let wt = self.inside(worktree)?;
        Ok(self
            .git(AllowedGitSubcommand::RevParse, &["HEAD"], &wt)?
            .trim()
            .to_string())
    }

    /// Whether `worktree` holds commits that `base` does not.
    pub fn is_ahead(&self, worktree: &Path, base: &str) -> Result<bool, OrchestratorError> {
        valid_ref(base)?;
        let wt = self.inside(worktree)?;
        let range = format!("{base}..HEAD");
        let count = self.git(AllowedGitSubcommand::RevList, &["--count", &range], &wt)?;
        Ok(count.trim() != "0")
    }

    /// Commits every change in `worktree`, untracked files included, without
    /// running hooks. `None` when there was nothing to commit.
    pub fn checkpoint(
        &self,
        worktree: &Path,
        message: &str,
    ) -> Result<Option<String>, OrchestratorError> {
        let message = message.trim();
        if message.is_empty()
            || message.chars().count() > MAX_MESSAGE_CHARS
            || message.chars().any(char::is_control)
        {
            return Err(OrchestratorError::InvalidId(
                "a checkpoint message is one short line".into(),
            ));
        }
        let wt = self.inside(worktree)?;
        self.git(AllowedGitSubcommand::Add, &["-A"], &wt)?;
        if self.is_clean(&wt)? {
            return Ok(None);
        }
        self.git(
            AllowedGitSubcommand::Commit,
            &["--no-verify", "-q", "-m", message],
            &wt,
        )?;
        let head = self.git(AllowedGitSubcommand::RevParse, &["HEAD"], &wt)?;
        Ok(Some(head.trim().to_string()))
    }

    /// Rebases the branch in `worktree` onto `base`. A conflict is aborted and its
    /// files reported, so no half-done rebase is left behind.
    pub fn rebase_onto(&self, worktree: &Path, base: &str) -> Result<Rebase, OrchestratorError> {
        valid_ref(base)?;
        let wt = self.inside(worktree)?;
        if self.git(AllowedGitSubcommand::Rebase, &[base], &wt).is_ok() {
            let head = self.git(AllowedGitSubcommand::RevParse, &["HEAD"], &wt)?;
            return Ok(Rebase::Clean {
                head: head.trim().to_string(),
            });
        }
        let conflicts = self
            .git(
                AllowedGitSubcommand::Diff,
                &["--name-only", "--diff-filter=U"],
                &wt,
            )
            .unwrap_or_default();
        let aborted = self.git(AllowedGitSubcommand::Rebase, &["--abort"], &wt);
        let files: Vec<String> = conflicts
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        match (files.is_empty(), aborted) {
            (false, Ok(_)) => Ok(Rebase::Conflicts { files }),
            (false, Err(abort)) => Err(abort),
            (true, _) => Err(OrchestratorError::Git(format!(
                "the rebase onto {base} did not start"
            ))),
        }
    }

    /// Removes a Foundry worktree, with any changes in it.
    pub fn remove(&self, worktree: &Path) -> Result<(), OrchestratorError> {
        let wt = self.inside(worktree)?;
        self.git(
            AllowedGitSubcommand::Worktree,
            &["remove", "--force", utf8(&wt)?],
            &self.repo,
        )?;
        Ok(())
    }

    /// Forgets worktrees whose folders are gone.
    pub fn prune(&self) -> Result<(), OrchestratorError> {
        self.git(AllowedGitSubcommand::Worktree, &["prune"], &self.repo)?;
        Ok(())
    }

    /// Deletes a local `foundry/…` branch; any other branch is refused.
    pub fn delete_branch(&self, branch: &str) -> Result<(), OrchestratorError> {
        if !is_foundry_branch(branch) {
            return Err(OrchestratorError::InvalidId(branch.to_string()));
        }
        self.git(AllowedGitSubcommand::Branch, &["-D", branch], &self.repo)?;
        Ok(())
    }

    /// Whether `git status --porcelain` lists nothing, untracked files included.
    pub fn is_clean(&self, worktree: &Path) -> Result<bool, OrchestratorError> {
        let wt = self.inside(worktree)?;
        let status = self.git(
            AllowedGitSubcommand::Status,
            &["--porcelain", "--untracked-files=all"],
            &wt,
        )?;
        Ok(status.trim().is_empty())
    }
}

/// Where the `gitdir:` file at `dir/.git` points; `None` for anything else.
fn gitdir_of(dir: &Path) -> Option<PathBuf> {
    let path = dir.join(".git");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    Some(dir.join(text.strip_prefix("gitdir:")?.trim()))
}

fn utf8(path: &Path) -> Result<&str, OrchestratorError> {
    path.to_str()
        .ok_or_else(|| OrchestratorError::Unsafe("the worktree path is not UTF-8".into()))
}
