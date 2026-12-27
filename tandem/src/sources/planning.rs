//! Specs, sprints and active work, read from the workspace folders or from the database.
//!
//! Both sources go through the same parsers, so a migrated workspace shows what it showed before.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::inprogress::{InProgressEntry, parse_in_progress, parse_in_progress_text};
use super::specs::{Phase, is_phase_dir, load_phases, parse_archived_phases, parse_phase_texts};
use super::sprints::{Sprint, active_sprint, load_active_sprint};

const FILE_ONLY: &str = "only a file, not in the database yet";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanningView {
    pub phases: Vec<Phase>,
    pub sprint: Option<Sprint>,
    pub entries: Vec<InProgressEntry>,
}

impl PlanningView {
    pub fn from_folders(workspace: &Path) -> Self {
        Self {
            phases: load_phases(workspace),
            sprint: load_active_sprint(workspace),
            entries: parse_in_progress(&workspace.join("specs").join("in-progress.md")),
        }
    }

    /// Adds what only the folders hold: the Foundry and Factory Mode can still write plans there.
    pub fn with_file_only(mut self, workspace: &Path) -> Self {
        let stored: BTreeSet<String> = self.phases.iter().map(|p| p.name.clone()).collect();
        for mut phase in load_phases(workspace) {
            if phase.archived || stored.contains(&phase.name) {
                continue;
            }
            if phase.warning.is_empty() {
                phase.warning = FILE_ONLY.to_string();
            }
            self.phases.push(phase);
        }
        if self.sprint.is_none() {
            self.sprint = load_active_sprint(workspace);
        }
        self
    }
}

/// The stored documents the status views need, by document id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanningText {
    files: BTreeMap<String, String>,
}

fn is_wanted(id: &str) -> bool {
    (id.starts_with("specs/") && id.ends_with(".md"))
        || (id.starts_with("sprints/") && id.ends_with("/sprint.md"))
}

impl PlanningText {
    pub fn from_documents(documents: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            files: documents
                .into_iter()
                .filter(|(id, _)| is_wanted(id))
                .collect(),
        }
    }

    /// Takes over one stored document row; returns whether anything shown can have changed.
    pub fn apply_row(&mut self, id: &str, row: &Value) -> bool {
        if !is_wanted(id) {
            return false;
        }
        let deleted = row.get("deleted").and_then(Value::as_bool) == Some(true);
        match row.get("body").and_then(Value::as_str) {
            Some(body) if !deleted => {
                self.files
                    .insert(id.to_string(), body.to_string())
                    .as_deref()
                    != Some(body)
            }
            _ => self.files.remove(id).is_some(),
        }
    }

    pub fn view(&self) -> PlanningView {
        let names: BTreeSet<&str> = self
            .files
            .keys()
            .filter_map(|id| {
                id.strip_prefix("specs/")?
                    .split_once('/')
                    .map(|(dir, _)| dir)
            })
            .filter(|dir| is_phase_dir(dir))
            .collect();
        let mut phases: Vec<Phase> = names
            .iter()
            .map(|name| {
                let text = |file: &str| self.files.get(&format!("specs/{name}/{file}")).cloned();
                parse_phase_texts(name, text("impl.md"), |task| text(&format!("{task}.md")))
            })
            .collect();
        if let Some(completed) = self.files.get("specs/compiled/completed.md") {
            phases.extend(
                parse_archived_phases(completed)
                    .into_iter()
                    .filter(|p| !names.contains(p.name.as_str())),
            );
        }
        let sprints = self.files.iter().filter_map(|(id, text)| {
            let dir = id.strip_prefix("sprints/")?.strip_suffix("/sprint.md")?;
            Some((dir.to_string(), text.clone()))
        });
        PlanningView {
            phases,
            sprint: active_sprint(sprints),
            entries: self
                .files
                .get("specs/in-progress.md")
                .map(|text| parse_in_progress_text(text))
                .unwrap_or_default(),
        }
    }
}

/// Whether the database, not the folders, holds this workspace's specs, sprints and notes.
pub fn database_is_in_charge(workspace: &Path) -> bool {
    std::fs::read(workspace.join(".factory").join("workspace.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|value| value.get("authority").and_then(Value::as_str) == Some("store"))
}
