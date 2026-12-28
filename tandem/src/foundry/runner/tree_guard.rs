//! Compares folders before and after a run, to catch a change the agent may not make.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::factory::broker::git::{AllowedGitSubcommand, run_git};
use crate::foundry::config::CONFIG_FILE;

const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Each watched path, with a hash of what is on disk.
pub type Snapshot = BTreeMap<String, Option<String>>;

/// Each path `git status` reports in `tree`.
pub fn snapshot(tree: &Path) -> Result<Snapshot, String> {
    let out = run_git(
        AllowedGitSubcommand::Status,
        &[
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
        tree,
        GIT_TIMEOUT,
    )
    .map_err(|e| e.to_string())?;
    Ok(out
        .split('\0')
        .filter_map(|entry| entry.get(3..))
        .filter(|path| !path.is_empty())
        .map(|path| (path.to_string(), content_hash(&tree.join(path))))
        .collect())
}

fn content_hash(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let mut hasher = Sha256::new();
    if meta.file_type().is_symlink() {
        hasher.update(b"link:");
        hasher.update(std::fs::read_link(path).ok()?.to_string_lossy().as_bytes());
    } else if meta.is_file() {
        let mut file = std::fs::File::open(path).ok()?;
        io::copy(&mut file, &mut hasher).ok()?;
    } else {
        hasher.update(b"other");
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Paths whose state changed between the snapshots, outside `roots`.
pub fn changed_outside(before: &Snapshot, after: &Snapshot, roots: &[&str]) -> Vec<String> {
    let mut changed: Vec<String> = after
        .iter()
        .filter(|(path, hash)| before.get(*path) != Some(hash))
        .map(|(path, _)| path.clone())
        .chain(
            before
                .keys()
                .filter(|path| !after.contains_key(*path))
                .cloned(),
        )
        .filter(|path| {
            !roots.iter().any(|root| {
                path.strip_prefix(root)
                    .is_some_and(|rest| rest.starts_with('/'))
            })
        })
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

/// What an `agy` run must leave as it was: the Foundry's settings, the repository's hooks
/// and the settings git acts on, and each folder in `trees`.
#[derive(Debug, Clone)]
pub struct RunGuard {
    pub factory_dir: PathBuf,
    pub cwd: PathBuf,
    pub trees: Vec<PathBuf>,
}

impl RunGuard {
    /// The repository's shared `.git` folder.
    pub fn git_dir(cwd: &Path) -> Result<PathBuf, String> {
        let said = run_git(
            AllowedGitSubcommand::RevParse,
            &["--git-common-dir"],
            cwd,
            GIT_TIMEOUT,
        )
        .map_err(|e| e.to_string())?;
        cwd.join(said.trim())
            .canonicalize()
            .map_err(|e| e.to_string())
    }

    pub fn take(&self) -> Result<Snapshot, String> {
        let git = Self::git_dir(&self.cwd)?;
        let mut seen = Snapshot::new();
        for name in [CONFIG_FILE, "checks.toml", "personas.toml", "budget.toml"] {
            let key = if name == CONFIG_FILE {
                "the Foundry's settings".to_string()
            } else {
                format!(".factory/{name}")
            };
            seen.insert(key, content_hash(&self.factory_dir.join(name)));
        }
        let idle = self.factory_dir.join("idle-activities");
        for entry in std::fs::read_dir(&idle).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            seen.insert(
                format!(".factory/idle-activities/{name}"),
                content_hash(&entry.path()),
            );
        }
        seen.insert(
            "the worktree's .git file".into(),
            content_hash(&self.cwd.join(".git")),
        );
        for name in ["info/attributes", "info/exclude", "config.worktree"] {
            seen.insert(format!(".git/{name}"), content_hash(&git.join(name)));
        }
        if let Ok(wt_git) = run_git(
            AllowedGitSubcommand::RevParse,
            &["--git-dir"],
            &self.cwd,
            GIT_TIMEOUT,
        ) {
            let wt_cfg = self.cwd.join(wt_git.trim()).join("config.worktree");
            seen.insert("worktree/config.worktree".into(), content_hash(&wt_cfg));
        }
        seen.insert(".git/config".into(), config_hash(&git.join("config")));
        for entry in std::fs::read_dir(git.join("hooks"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            seen.insert(format!(".git/hooks/{name}"), content_hash(&entry.path()));
        }
        for tree in &self.trees {
            let name = tree.file_name().unwrap_or_default().to_string_lossy();
            for (path, hash) in snapshot(tree)? {
                seen.insert(format!("{name}/{path}"), hash);
            }
        }
        Ok(seen)
    }
}

const MAX_GIT_CONFIG_BYTES: u64 = 256 * 1024;

/// A hash of git's settings, skipping only the benign `[branch]` tracking keys
/// (`merge`, `vscode-merge-base`) that the Foundry's own pushes update.
fn config_hash(path: &Path) -> Option<String> {
    if std::fs::symlink_metadata(path).ok()?.is_symlink() {
        return content_hash(path);
    }
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(file, MAX_GIT_CONFIG_BYTES), &mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut in_branch = false;
    let mut pending_branch_header: Option<&str> = None;
    let mut hasher = Sha256::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_branch = line.starts_with("[branch \"") && line.ends_with("\"]");
            if in_branch {
                pending_branch_header = Some(line);
                continue;
            }
            pending_branch_header = None;
        }
        let skip_tracking = in_branch
            && (line.is_empty()
                || line.starts_with("merge =")
                || line.starts_with("vscode-merge-base =")
                || line == "remote = origin");
        if !skip_tracking {
            if let Some(hdr) = pending_branch_header.take() {
                hasher.update(hdr.as_bytes());
                hasher.update(b"\n");
            }
            hasher.update(line.as_bytes());
            hasher.update(b"\n");
        }
    }
    Some(format!("{:x}", hasher.finalize()))
}
