//! The plan review card: a plan's tasks and what changed since the version the
//! user last reviewed.

use std::collections::BTreeMap;

use crate::foundry::store::models::TaskRecord;

/// The parts of a task the plan review compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    pub code: String,
    pub title: String,
    pub owned_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub verify_cmd: Option<String>,
}

impl From<&TaskRecord> for TaskView {
    fn from(task: &TaskRecord) -> Self {
        Self {
            code: task.code.clone(),
            title: task.title.clone(),
            owned_paths: task.owned_paths.clone(),
            depends_on: task.depends_on.clone(),
            verify_cmd: task.verify_cmd.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(TaskView),
    Removed(TaskView),
    Changed {
        code: String,
        field: &'static str,
        from: String,
        to: String,
    },
}

/// Every task added, removed or changed from `old` to `new`, by task code.
pub fn diff(old: &[TaskView], new: &[TaskView]) -> Vec<Change> {
    let old: BTreeMap<&str, &TaskView> = old.iter().map(|t| (t.code.as_str(), t)).collect();
    let new: BTreeMap<&str, &TaskView> = new.iter().map(|t| (t.code.as_str(), t)).collect();
    let mut codes: Vec<&str> = old.keys().chain(new.keys()).copied().collect();
    codes.sort_unstable();
    codes.dedup();
    let mut changes = Vec::new();
    for code in codes {
        match (old.get(code), new.get(code)) {
            (None, Some(task)) => changes.push(Change::Added((*task).clone())),
            (Some(task), None) => changes.push(Change::Removed((*task).clone())),
            (Some(before), Some(after)) => {
                let fields = [
                    ("title", before.title.clone(), after.title.clone()),
                    (
                        "paths",
                        before.owned_paths.join(", "),
                        after.owned_paths.join(", "),
                    ),
                    (
                        "needs",
                        before.depends_on.join(", "),
                        after.depends_on.join(", "),
                    ),
                    (
                        "verify",
                        before.verify_cmd.clone().unwrap_or_default(),
                        after.verify_cmd.clone().unwrap_or_default(),
                    ),
                ];
                for (field, from, to) in fields {
                    if from != to {
                        changes.push(Change::Changed {
                            code: code.to_string(),
                            field,
                            from,
                            to,
                        });
                    }
                }
            }
            (None, None) => {}
        }
    }
    changes
}

fn task_line(mark: &str, word: &str, task: &TaskView) -> String {
    let mut line = format!("  {mark} {word} {} {}", task.code, task.title);
    if !task.owned_paths.is_empty() {
        line.push_str(&format!("  [{}]", task.owned_paths.join(", ")));
    }
    if !task.depends_on.is_empty() {
        line.push_str(&format!("  needs {}", task.depends_on.join(", ")));
    }
    line
}

fn quoted(text: &str) -> String {
    if text.is_empty() {
        "nothing".to_string()
    } else {
        format!("\"{text}\"")
    }
}

/// The card's lines: a heading, at most `max_changes` changes, then the commands.
pub fn card(spec: &str, tasks: usize, changes: &[Change], max_changes: usize) -> Vec<String> {
    let mut lines = vec![format!(
        "[PLAN REVIEW] {spec} · {tasks} task{} · DAG ok",
        if tasks == 1 { "" } else { "s" }
    )];
    if changes.is_empty() {
        lines.push("  no task changed since the last review".to_string());
    }
    for change in changes.iter().take(max_changes) {
        lines.push(match change {
            Change::Added(task) => task_line("+", "added", task),
            Change::Removed(task) => task_line("-", "removed", task),
            Change::Changed {
                code,
                field,
                from,
                to,
            } => format!(
                "  ~ changed {code} {field}: {} → {}",
                quoted(from),
                quoted(to)
            ),
        });
    }
    if changes.len() > max_changes {
        let more = changes.len() - max_changes;
        lines.push(format!(
            "  … {more} more change{}",
            if more == 1 { "" } else { "s" }
        ));
    }
    lines.push("  /build builds it (you merge each PR) · /revise <note> · /reject".to_string());
    lines
}
