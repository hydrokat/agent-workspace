//! The Foundry lives in `src/foundry/` and Factory Mode in `src/factory/`, so
//! removing Factory Mode means deleting `src/factory/`. These tests keep the two
//! from growing new dependencies on each other.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    out
}

/// Every `<prefix><module>` path used under `dir`, reduced to `<prefix><module>`.
fn used_modules(dir: &Path, prefix: &str, depth: usize) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for file in rs_files(dir) {
        let text = fs::read_to_string(&file).unwrap();
        for (i, _) in text.match_indices(prefix) {
            let rest = &text[i + prefix.len()..];
            let mut parts = Vec::new();
            let mut tail = rest;
            for _ in 0..depth {
                let end = tail
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(tail.len());
                parts.push(&tail[..end]);
                match tail[end..].strip_prefix("::") {
                    Some(next) => tail = next,
                    None => break,
                }
            }
            found.insert(format!("{prefix}{}", parts.join("::")));
        }
    }
    found
}

#[test]
fn foundry_modules_live_under_src_foundry() {
    for dir in ["store", "orchestrator", "runner", "git", "forge", "tui"] {
        assert!(
            src().join("foundry").join(dir).is_dir(),
            "src/foundry/{dir}"
        );
    }
    assert!(src().join("foundry/config.rs").is_file());
    assert!(src().join("foundry/runner/session.rs").is_file());
    assert!(src().join("foundry/git/worktrees.rs").is_file());
    assert!(src().join("foundry/orchestrator/staging.rs").is_file());
    for gone in [
        "factory/foundry_db",
        "factory/orchestrator",
        "factory/staging.rs",
        "foundry_tui",
    ] {
        assert!(!src().join(gone).exists(), "src/{gone} should have moved");
    }
}

#[test]
fn factory_mode_uses_only_the_foundry_staging_check() {
    let used = used_modules(&src().join("factory"), "crate::foundry::", 2);
    let allowed: BTreeSet<String> = ["crate::foundry::orchestrator::staging"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(used, allowed);
}

#[test]
fn foundry_uses_only_the_shared_factory_modules() {
    let used = used_modules(&src().join("foundry"), "crate::factory::", 1);
    let shared: BTreeSet<String> = [
        "approval",
        "argv",
        "broker",
        "commands",
        "events",
        "model",
        "redact",
        "sdk",
        "store",
        // The one-time import of Factory Mode's data reads its errors.
        "FactoryError",
    ]
    .into_iter()
    .map(|m| format!("crate::factory::{m}"))
    .collect();
    let extra: Vec<_> = used.difference(&shared).collect();
    assert!(extra.is_empty(), "new Factory Mode dependencies: {extra:?}");
}
