//! The `.factory/` directory.

use std::fs;
use std::path::{Path, PathBuf};

use super::{FoundryDbError, SCHEMA, guard_symlink, private_dir};
use crate::factory::store::write_atomic;

const SUBDIRS: [&str; 4] = ["state.db", "logs", "worktrees", "idle-activities"];
/// Written into a `.gitignore` that someone else created without ignoring everything.
const OWN_ENTRIES: [&str; 5] = [
    "state.db*",
    "foundry.sock",
    "logs/",
    "worktrees/",
    "schema.surql",
];

pub fn factory_root(workspace: &Path) -> PathBuf {
    workspace.join(".factory")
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
    for name in ["state.db.lock", "foundry.sock"] {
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
    Ok(root)
}
