use std::path::{Path, PathBuf};

use crate::sources::codebases::list_codebases;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub name: String,
    pub path: PathBuf,
}

pub fn discover(workspace: &Path) -> Vec<RepoRef> {
    let mut repos: Vec<RepoRef> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();

    let mut push = |name: String, path: PathBuf| {
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        if seen.contains(&canonical) {
            return;
        }
        seen.push(canonical.clone());
        let name = unique_name(&repos, name);
        repos.push(RepoRef {
            name,
            path: canonical,
        });
    };

    if workspace.join(".git").exists() {
        let name = workspace
            .file_name()
            .map(|n| crate::sanitize::clean(&n.to_string_lossy()))
            .unwrap_or_else(|| "workspace".to_string());
        push(name, workspace.to_path_buf());
    }

    for codebase in list_codebases(workspace) {
        if codebase.exists && codebase.is_git {
            push(codebase.name, codebase.path);
        }
    }

    repos
}

fn unique_name(existing: &[RepoRef], base: String) -> String {
    if !existing.iter().any(|r| r.name == base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base} ({n})"))
        .find(|candidate| !existing.iter().any(|r| &r.name == candidate))
        .expect("unbounded range always yields a free name")
}

pub fn valid_repo_link_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn detect_git_branch(repo_path: &Path) -> String {
    crate::factory::broker::git::run_git(
        crate::factory::broker::git::AllowedGitSubcommand::RevParse,
        &["--abbrev-ref", "HEAD"],
        repo_path,
        std::time::Duration::from_secs(5),
    )
    .ok()
    .map(|b| b.trim().to_string())
    .filter(|b| !b.is_empty())
    .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(unix)]
pub fn link_codebase_repo(
    workspace: &Path,
    raw_target: &Path,
    custom_name: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let ws_canon = std::fs::canonicalize(workspace)
        .map_err(|e| format!("cannot resolve workspace root: {e}"))?;
    let target = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        ws_canon.join(raw_target)
    };
    let target_canon = std::fs::canonicalize(&target)
        .map_err(|_| format!("target path does not exist: {}", raw_target.display()))?;
    if !target_canon.is_dir() || !target_canon.join(".git").exists() {
        return Err(format!(
            "target must be a git repository directory: {}",
            target_canon.display()
        ));
    }
    if target_canon == ws_canon {
        return Err("refusing to link the workspace into itself".to_string());
    }
    if ws_canon.starts_with(&target_canon) {
        return Err(
            "refusing to link a parent of the workspace (would create a symlink loop)".to_string(),
        );
    }
    if target_canon.starts_with(&ws_canon) {
        return Err("directory is already inside the workspace; no link needed".to_string());
    }
    let name = custom_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            target_canon
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .ok_or_else(|| "cannot derive link name from target path".to_string())?;
    if !valid_repo_link_name(&name) {
        return Err(format!(
            "invalid link name {name:?}: use letters, digits, '.', '_' or '-'"
        ));
    }
    let link_root = ws_canon.join("codebase-symlinks");
    if let Ok(meta) = std::fs::symlink_metadata(&link_root)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to write inside symlinked codebase-symlinks directory".to_string());
    }
    std::fs::create_dir_all(&link_root)
        .map_err(|e| format!("cannot create codebase-symlinks directory: {e}"))?;
    let dest = link_root.join(&name);
    if std::fs::symlink_metadata(&dest).is_ok() {
        let existing = std::fs::canonicalize(&dest).ok();
        if existing.as_deref() == Some(target_canon.as_path()) {
            return Ok((name, target_canon));
        }
        return Err(format!(
            "codebase-symlinks/{name} already exists and points elsewhere"
        ));
    }
    let rel = relative_path(&link_root, &target_canon);
    std::os::unix::fs::symlink(&rel, &dest)
        .map_err(|e| format!("failed to create symlink codebase-symlinks/{name}: {e}"))?;
    Ok((name, target_canon))
}

#[cfg(not(unix))]
pub fn link_codebase_repo(
    _workspace: &Path,
    _raw_target: &Path,
    _custom_name: Option<&str>,
) -> Result<(String, PathBuf), String> {
    Err("creating codebase symlinks requires Unix".to_string())
}

#[cfg(unix)]
fn relative_path(from_dir: &Path, to_path: &Path) -> PathBuf {
    let from_parts: Vec<_> = from_dir.components().collect();
    let to_parts: Vec<_> = to_path.components().collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for _ in common..from_parts.len() {
        rel.push("..");
    }
    for part in &to_parts[common..] {
        rel.push(part.as_os_str());
    }
    rel
}
