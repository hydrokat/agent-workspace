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
