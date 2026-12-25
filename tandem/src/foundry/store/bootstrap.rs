//! The `.factory/` directory.

use std::fs;
use std::path::{Path, PathBuf};

use super::{FoundryDbError, SCHEMA, guard_symlink, private_dir};
use crate::factory::store::write_atomic;

const SUBDIRS: [&str; 4] = ["state.db", "logs", "worktrees", "idle-activities"];
/// Written into a `.gitignore` that someone else created without ignoring everything.
const OWN_ENTRIES: [&str; 6] = [
    "state.db*",
    "foundry.sock",
    "host.token",
    "logs/",
    "worktrees/",
    "schema.surql",
];

pub fn factory_root(workspace: &Path) -> PathBuf {
    workspace.join(".factory")
}

pub fn host_token_path(workspace: &Path) -> PathBuf {
    factory_root(workspace).join("host.token")
}

pub fn ensure_host_token(workspace: &Path) -> Result<String, FoundryDbError> {
    let root = ensure_factory_layout(workspace)?;
    let path = root.join("host.token");
    guard_symlink(&path)?;
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            super::private_file(&path)?;
            return Ok(trimmed.to_string());
        }
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    write_private(&path, &format!("{token}\n"))?;
    super::private_file(&path)?;
    Ok(token)
}

pub fn read_host_token(workspace: &Path) -> Result<String, FoundryDbError> {
    let path = host_token_path(workspace);
    guard_symlink(&path)?;
    let text = fs::read_to_string(&path)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FoundryDbError::InvalidInput(
            "host token file is empty".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn is_workspace_root(dir: &Path) -> bool {
    dir.join(".factory").is_dir()
        || dir.join(".agent-workspace").is_dir()
        || (dir.join("specs").is_dir()
            && dir.join("sprints").is_dir()
            && dir.join("knowledgebase").is_dir())
}

pub fn resolve_workspace(
    explicit: Option<&Path>,
    env_override: Option<&Path>,
    start: &Path,
) -> Result<PathBuf, FoundryDbError> {
    if let Some(root) = explicit {
        guard_symlink(root)?;
        if root.is_dir() {
            return Ok(root.to_path_buf());
        }
        return Err(FoundryDbError::InvalidInput(format!(
            "workspace root does not exist: {}",
            root.display()
        )));
    }
    if let Some(root) = env_override
        && !root.as_os_str().is_empty()
    {
        guard_symlink(root)?;
        if root.is_dir() {
            return Ok(root.to_path_buf());
        }
        return Err(FoundryDbError::InvalidInput(format!(
            "TANDEM_WORKSPACE does not exist: {}",
            root.display()
        )));
    }

    let mut current = Some(start);
    while let Some(dir) = current {
        // Skip nested `.factory/worktrees/<name>` workspaces so worktrees resolve to the host workspace.
        let in_worktree = dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "worktrees")
            && dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .is_some_and(|name| name == ".factory");
        if !in_worktree && is_workspace_root(dir) {
            return Ok(dir.to_path_buf());
        }
        current = dir.parent();
    }

    Err(FoundryDbError::InvalidInput(format!(
        "could not find workspace root from {}; pass --root or set TANDEM_WORKSPACE",
        start.display()
    )))
}

fn write_private(path: &Path, text: &str) -> Result<(), FoundryDbError> {
    write_atomic(path, text.as_bytes()).map_err(|e| FoundryDbError::Backend(e.to_string()))
}

/// Creates `.factory/` with owner-only access and returns it. Nothing is created
/// when any path in the layout is a symlink.
pub fn ensure_factory_layout(workspace: &Path) -> Result<PathBuf, FoundryDbError> {
    let root = factory_root(workspace);
    let gitignore = root.join(".gitignore");
    let schema = root.join("schema.surql");
    guard_symlink(&root)?;
    for name in SUBDIRS {
        guard_symlink(&root.join(name))?;
    }
    for path in [&gitignore, &schema] {
        guard_symlink(path)?;
    }
    for name in [
        "state.db.lock",
        "dashboard.lock",
        "foundry.sock",
        "host.token",
    ] {
        guard_symlink(&root.join(name))?;
    }

    private_dir(&root)?;
    for name in SUBDIRS {
        private_dir(&root.join(name))?;
    }

    let ignored = match fs::read_to_string(&gitignore) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let wanted = match ignored {
        None => "*\n".to_string(),
        Some(text) if text.lines().any(|l| l == "*") => text,
        Some(mut text) => {
            for entry in OWN_ENTRIES {
                if !text.lines().any(|l| l == entry) {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(entry);
                    text.push('\n');
                }
            }
            text
        }
    };
    write_private(&gitignore, &wanted)?;
    write_private(&schema, SCHEMA)?;
    let _ = ensure_root_gitignore_has_factory(workspace);
    Ok(root)
}

pub fn ensure_root_gitignore_has_factory(workspace: &Path) -> Result<bool, FoundryDbError> {
    let gitignore = workspace.join(".gitignore");
    guard_symlink(&gitignore)?;
    let existing = match fs::read_to_string(&gitignore) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let already_ignored = existing
        .lines()
        .map(str::trim)
        .any(|l| matches!(l, ".factory" | ".factory/" | "/.factory" | "/.factory/"));
    if already_ignored {
        return Ok(false);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".factory/\n");
    write_private(&gitignore, &updated)?;
    Ok(true)
}
