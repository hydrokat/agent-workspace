//! `specs/<phase>/tasks.json`, the task manifest the planner writes, checked
//! against the task files before a plan goes to review.
//!
//! The manifest only confirms the Markdown: tasks are imported from the task
//! files by the Markdown sync, never from the manifest itself.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use super::sync::PlannedTask;

pub const MANIFEST_FILE: &str = "tasks.json";
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
pub const MAX_MANIFEST_TASKS: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    tasks: Vec<ManifestTask>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestTask {
    pub code: String,
    pub title: String,
    #[serde(default)]
    pub owned_paths: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub verify_cmd: Option<String>,
}

/// Reads the manifest in `spec_dir`: a plain file of at most
/// [`MAX_MANIFEST_BYTES`] with at most [`MAX_MANIFEST_TASKS`] tasks and no
/// unknown fields.
pub fn read_manifest(spec_dir: &Path) -> Result<Vec<ManifestTask>, String> {
    let path = spec_dir.join(MANIFEST_FILE);
    let meta =
        std::fs::symlink_metadata(&path).map_err(|_| format!("there is no {MANIFEST_FILE}"))?;
    if !meta.file_type().is_file() {
        return Err(format!("{MANIFEST_FILE} is not a plain file"));
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "{MANIFEST_FILE} is larger than {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|_| format!("{MANIFEST_FILE} is not readable text"))?;
    parse_manifest(&text)
}

/// Parses and validates a `tasks.json` document body against manifest limits.
pub fn parse_manifest(text: &str) -> Result<Vec<ManifestTask>, String> {
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "{MANIFEST_FILE} is larger than {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    let manifest: Manifest = serde_json::from_str(text)
        .map_err(|e| format!("{MANIFEST_FILE} does not match the manifest format: {e}"))?;
    if manifest.tasks.len() > MAX_MANIFEST_TASKS {
        return Err(format!(
            "{MANIFEST_FILE} has more than {MAX_MANIFEST_TASKS} tasks"
        ));
    }
    Ok(manifest.tasks)
}

/// What is wrong with `manifest` against the task files, in a stable order.
/// `safe_path` normalises an owned path, or refuses one that leaves the
/// repository.
pub fn check_manifest(
    manifest: &[ManifestTask],
    tasks: &[PlannedTask],
    safe_path: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in manifest {
        if !is_code(&entry.code) {
            problems.push(format!(
                "{:?} is not a task code like t-001",
                short(&entry.code)
            ));
        } else if !seen.insert(entry.code.as_str()) {
            problems.push(format!("{} is listed twice", entry.code));
        }
        for path in &entry.owned_paths {
            if safe_path(path).is_none() {
                problems.push(format!(
                    "{}: {:?} is not a path inside the repository",
                    entry.code,
                    short(path)
                ));
            }
        }
    }
    let files: BTreeMap<&str, &PlannedTask> = tasks.iter().map(|t| (t.code.as_str(), t)).collect();
    for entry in manifest.iter().filter(|e| is_code(&e.code)) {
        let Some(task) = files.get(entry.code.as_str()) else {
            problems.push(format!(
                "{} is in {MANIFEST_FILE} but has no task file",
                entry.code
            ));
            continue;
        };
        if entry.title.trim() != task.title {
            problems.push(format!(
                "{}: the title is {:?} in {MANIFEST_FILE} and {:?} in its task file",
                entry.code,
                short(&entry.title),
                short(&task.title)
            ));
        }
        let paths: BTreeSet<String> = entry
            .owned_paths
            .iter()
            .filter_map(|p| safe_path(p))
            .collect();
        let file_paths: BTreeSet<String> = task.owned_paths.iter().cloned().collect();
        if paths != file_paths && paths.len() == entry.owned_paths.len() {
            problems.push(format!(
                "{}: the owned paths differ from the task file's Affected Paths",
                entry.code
            ));
        }
        let deps: BTreeSet<&str> = entry.depends_on.iter().map(String::as_str).collect();
        let file_deps: BTreeSet<&str> = task.depends_on.iter().map(String::as_str).collect();
        if deps != file_deps {
            problems.push(format!(
                "{}: depends_on differs from the task file's Depends On",
                entry.code
            ));
        }
        if entry.verify_cmd.as_deref().map(str::trim) != task.verify_cmd.as_deref() {
            problems.push(format!(
                "{}: verify_cmd differs from the task file's Verify",
                entry.code
            ));
        }
    }
    for task in tasks {
        if !seen.contains(task.code.as_str()) {
            problems.push(format!(
                "{} has a task file but no entry in {MANIFEST_FILE}",
                task.code
            ));
        }
    }
    problems.extend(dag_problems(manifest));
    problems
}

/// Dangling dependencies and cycles among the manifest's own entries.
fn dag_problems(manifest: &[ManifestTask]) -> Vec<String> {
    let codes: BTreeSet<&str> = manifest.iter().map(|e| e.code.as_str()).collect();
    let mut problems: Vec<String> = manifest
        .iter()
        .flat_map(|e| {
            e.depends_on
                .iter()
                .filter(|d| !codes.contains(d.as_str()))
                .map(move |d| format!("{} depends on {:?}, which is not listed", e.code, short(d)))
        })
        .collect();
    let mut remaining: BTreeMap<&str, BTreeSet<&str>> = manifest
        .iter()
        .map(|e| {
            (
                e.code.as_str(),
                e.depends_on
                    .iter()
                    .map(String::as_str)
                    .filter(|d| codes.contains(d))
                    .collect(),
            )
        })
        .collect();
    loop {
        let ready: Vec<&str> = remaining
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(code, _)| *code)
            .collect();
        if ready.is_empty() {
            break;
        }
        for code in &ready {
            remaining.remove(code);
        }
        for deps in remaining.values_mut() {
            deps.retain(|d| !ready.contains(d));
        }
    }
    if !remaining.is_empty() {
        let cycle: Vec<&str> = remaining.keys().copied().collect();
        problems.push(format!(
            "tasks depend on each other in a cycle: {}",
            cycle.join(", ")
        ));
    }
    problems
}

fn is_code(code: &str) -> bool {
    code.strip_prefix("t-")
        .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn short(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(80).collect()
}
