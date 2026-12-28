use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{ChildWaitOutcome, MAX_BROKER_OUTPUT_BYTES, wait_child_with_timeout_and_drain};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedGitSubcommand {
    RevParse,
    RevList,
    SymbolicRef,
    Status,
    Branch,
    Worktree,
    Diff,
    Fetch,
    Remote,
    Add,
    Commit,
    Push,
    SparseCheckout,
    /// The Foundry's rebase onto a base branch; not offered to Factory Mode, so
    /// `parse` does not accept it.
    Rebase,
}

impl AllowedGitSubcommand {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RevParse => "rev-parse",
            Self::RevList => "rev-list",
            Self::SymbolicRef => "symbolic-ref",
            Self::Status => "status",
            Self::Branch => "branch",
            Self::Worktree => "worktree",
            Self::Diff => "diff",
            Self::Fetch => "fetch",
            Self::Remote => "remote",
            Self::Add => "add",
            Self::Commit => "commit",
            Self::Push => "push",
            Self::SparseCheckout => "sparse-checkout",
            Self::Rebase => "rebase",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rev-parse" => Some(Self::RevParse),
            "rev-list" => Some(Self::RevList),
            "symbolic-ref" => Some(Self::SymbolicRef),
            "status" => Some(Self::Status),
            "branch" => Some(Self::Branch),
            "worktree" => Some(Self::Worktree),
            "diff" => Some(Self::Diff),
            "fetch" => Some(Self::Fetch),
            "remote" => Some(Self::Remote),
            "add" => Some(Self::Add),
            "commit" => Some(Self::Commit),
            "push" => Some(Self::Push),
            "sparse-checkout" => Some(Self::SparseCheckout),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git timed out")]
    Timeout,
    #[error("git {subcommand} refused: {reason}")]
    Refused { subcommand: String, reason: String },
    #[error("git {subcommand} failed: {stderr}")]
    Failed { subcommand: String, stderr: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The only branches the Foundry pushes by refspec or deletes:
/// `foundry/sprint-<x>` and `foundry/hotfix-<x>`, optionally followed by
/// `/<task>`. Re-exported as `foundry::git::refs::is_foundry_branch`.
pub fn is_foundry_branch(branch: &str) -> bool {
    const MAX_LEN: usize = 100;
    let Some(rest) = branch.strip_prefix("foundry/") else {
        return false;
    };
    let Some(rest) = rest
        .strip_prefix("sprint-")
        .or_else(|| rest.strip_prefix("hotfix-"))
    else {
        return false;
    };
    let part = |name: &str| {
        !name.is_empty()
            && !name.starts_with('-')
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    let shape = match rest.split_once('/') {
        None => part(rest),
        Some((lane, task)) => part(lane) && part(task),
    };
    shape && branch.len() <= MAX_LEN
}

fn is_protected_branch_ref(branch: &str) -> bool {
    let trimmed = branch
        .trim()
        .strip_prefix("refs/heads/")
        .unwrap_or(branch.trim());
    matches!(trimmed, "main" | "master" | "trunk")
}

fn validate_push_args(args: &[&str]) -> Result<(), GitError> {
    if args.len() == 4 && args[..3] == ["origin", "--delete", "--"] {
        return if is_foundry_branch(args[3]) {
            Ok(())
        } else {
            Err(GitError::Refused {
                subcommand: "push".to_string(),
                reason: format!(
                    "only foundry/sprint-* and foundry/hotfix-* may be deleted, not '{}'",
                    args[3]
                ),
            })
        };
    }
    if let ["origin", refspec] = args
        && let Some(branch) = refspec.strip_prefix("HEAD:refs/heads/")
    {
        return if is_foundry_branch(branch) {
            Ok(())
        } else {
            Err(GitError::Refused {
                subcommand: "push".to_string(),
                reason: format!("only a foundry/ branch may be pushed by refspec, not '{refspec}'"),
            })
        };
    }
    if args.len() != 3 || args[0] != "-u" || args[1] != "origin" {
        return Err(GitError::Refused {
            subcommand: "push".to_string(),
            reason:
                "push only permits `-u origin <branch>`, `origin HEAD:refs/heads/<foundry branch>` and `origin --delete -- <foundry branch>`"
                    .to_string(),
        });
    }
    let branch = args[2];
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.starts_with('+')
        || branch.contains(':')
        || branch.chars().any(char::is_whitespace)
    {
        return Err(GitError::Refused {
            subcommand: "push".to_string(),
            reason: format!("invalid push branch '{branch}'"),
        });
    }
    if is_protected_branch_ref(branch) {
        return Err(GitError::Refused {
            subcommand: "push".to_string(),
            reason: format!("refusing to push protected branch '{branch}'"),
        });
    }
    Ok(())
}

pub fn push_branch(cwd: &Path, branch: &str, timeout: Duration) -> Result<String, GitError> {
    run_git(
        AllowedGitSubcommand::Push,
        &["-u", "origin", branch],
        cwd,
        timeout,
    )
}

pub fn run_git(
    subcommand: AllowedGitSubcommand,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> Result<String, GitError> {
    run_git_with_config(&[], subcommand, args, cwd, timeout)
}

const HARDENED_GIT_BASE: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "protocol.ext.allow=never",
    "core.pager=cat",
    "diff.external=",
    "core.editor=false",
    "submodule.recurse=false",
    "gpg.program=false",
];

/// [`run_git`] with `key=value` settings that override the repository's own
/// config. They are passed as `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>` and
/// `GIT_CONFIG_VALUE_<n>`, which git reads with the precedence of `-c`.
pub fn run_git_with_config(
    config: &[&str],
    subcommand: AllowedGitSubcommand,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> Result<String, GitError> {
    if subcommand == AllowedGitSubcommand::Push {
        validate_push_args(args)?;
    }
    let mut cmd = Command::new("git");
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str()
            && name.starts_with("GIT_CONFIG_")
        {
            cmd.env_remove(name);
        }
    }
    let extra: &[&str] = if matches!(
        subcommand,
        AllowedGitSubcommand::Push | AllowedGitSubcommand::Fetch
    ) {
        &[]
    } else {
        &["protocol.file.allow=never", "core.sshCommand=false"]
    };
    let mut count = 0;
    for setting in HARDENED_GIT_BASE
        .iter()
        .chain(extra.iter())
        .chain(config.iter())
    {
        let Some((key, value)) = setting.split_once('=') else {
            return Err(GitError::Refused {
                subcommand: subcommand.as_str().to_string(),
                reason: format!("a config setting is `key=value`, not '{setting}'"),
            });
        };
        cmd.env(format!("GIT_CONFIG_KEY_{count}"), key)
            .env(format!("GIT_CONFIG_VALUE_{count}"), value);
        count += 1;
    }
    cmd.env("GIT_CONFIG_COUNT", count.to_string());
    cmd.arg(subcommand.as_str())
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    match wait_child_with_timeout_and_drain(&mut child, timeout, MAX_BROKER_OUTPUT_BYTES)? {
        ChildWaitOutcome::Exited {
            status,
            stdout,
            stderr,
        } => {
            if status.success() {
                Ok(String::from_utf8_lossy(&stdout).to_string())
            } else {
                Err(GitError::Failed {
                    subcommand: subcommand.as_str().to_string(),
                    stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
                })
            }
        }
        ChildWaitOutcome::TimedOut => Err(GitError::Timeout),
    }
}
