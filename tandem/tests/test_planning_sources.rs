use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use tandem::sources::planning::{PlanningText, PlanningView, database_is_in_charge};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tdm-plan-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn impl_md(title: &str) -> String {
    format!(
        "# Implementation Plan: {title}\n\n## Branch Strategy\n- **Working Branch**: feature/x\n- **Merge Target**: trunk\n\n\
         ## Timeline\n- **t-001**: One (Done)\n- **t-002**: Two (In Progress)\n- **t-003**: Three (Blocked)\n\n\
         ## Tasks\n- [x] t-001: One\n- [ ] t-002: Two\n- [ ] t-003: Three\n"
    )
}

fn workspace() -> TempDir {
    let ws = TempDir::new();
    ws.write("specs/p-001-demo/impl.md", &impl_md("First"));
    ws.write(
        "specs/p-001-demo/t-001.md",
        "# t-001\n\n## Objectives\n- [x] a\n- [x] b\n\n## Status\n- [x] Done\n",
    );
    ws.write(
        "specs/p-001-demo/t-002.md",
        "# t-002\n\n## Objectives\n- [x] a\n- [ ] b\n- [ ] c\n\n## Status\n- [x] In Review\n",
    );
    ws.write("specs/p-002-demo/t-001.md", "# no plan here\n");
    ws.write("specs/notes/impl.md", "# not a phase\n");
    ws.write(
        "specs/compiled/completed.md",
        "# Completed\n\n## p-000-old: Old work\n\n| Task | Title |\n|---|---|\n| t-001 | Gone |\n\n## p-001-demo: Shadowed\n",
    );
    ws.write(
        "specs/in-progress.md",
        "# In Progress\n\n### p-001-demo — First\n- **Ongoing:** t-002\n- **Next step:** test\n",
    );
    for (id, status) in [("s-001-a", "closed"), ("s-002-b", "open")] {
        ws.write(
            &format!("sprints/{id}/sprint.md"),
            &format!(
                "# Sprint {id}: Title\n\n## Metadata\n- **Status**: {status}\n\n## Prioritized Scope\n\
                 | Phase | RICE | MoSCoW | Effort |\n|---|---|---|---|\n| p-001-demo | 5 | Must Have | 2 |\n"
            ),
        );
    }
    ws.write("sprints/s-002-b/brd.html", "<p>x</p>");
    ws
}

fn documents(root: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let id = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((id, fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn the_database_shows_what_the_folders_showed() {
    let ws = workspace();
    let folders = PlanningView::from_folders(&ws.0);
    let stored = PlanningText::from_documents(documents(&ws.0)).view();
    assert_eq!(stored, folders);

    let first = &stored.phases[0];
    assert_eq!(
        (first.title.as_str(), first.branch.as_str()),
        ("First", "feature/x")
    );
    let states: Vec<_> = first
        .tasks
        .iter()
        .map(|t| (t.status.as_str(), t.objectives_done, t.objectives_total))
        .collect();
    assert_eq!(
        states,
        [("Done", 2, 2), ("In Review", 1, 3), ("Blocked", 0, 0)]
    );
    assert!(stored.phases[1].warning.contains("impl.md missing"));
    assert_eq!(
        stored.phases.len(),
        3,
        "the archived copy of p-001 is not repeated"
    );
    assert!(stored.phases[2].archived);
    assert_eq!(stored.sprint.as_ref().unwrap().id, "s-002-b");
    assert_eq!(stored.entries[0].spec, "p-001-demo");
}

#[test]
fn a_changed_or_deleted_document_changes_the_view() {
    let ws = workspace();
    let mut text = PlanningText::from_documents(documents(&ws.0));
    let id = "specs/p-001-demo/t-002.md";
    let row = |body: &str, deleted: bool| json!({ "body": body, "deleted": deleted });

    assert!(text.apply_row(id, &row("## Status\n- [x] Done\n", false)));
    assert_eq!(text.view().phases[0].tasks[1].status, "Done");
    assert!(
        !text.apply_row(id, &row("## Status\n- [x] Done\n", false)),
        "same text"
    );
    assert!(text.apply_row(id, &row("## Status\n- [x] Done\n", true)));
    assert_eq!(
        text.view().phases[0].tasks[1].status,
        "In Progress",
        "the timeline is left"
    );
    assert!(!text.apply_row("knowledgebase/a.md", &row("x", false)));
    assert!(!text.apply_row("sprints/s-002-b/brd.html", &row("x", false)));
}

#[test]
fn plans_that_are_only_files_are_shown_and_marked() {
    let ws = workspace();
    let documents = documents(&ws.0)
        .into_iter()
        .filter(|(id, _)| !id.starts_with("specs/p-001"));
    let view = PlanningText::from_documents(documents).view();
    let merged = view.with_file_only(&ws.0);
    let added = merged
        .phases
        .iter()
        .find(|p| p.name == "p-001-demo")
        .unwrap();
    assert!(!added.archived || added.warning.is_empty());
    let marked = PlanningText::default().view().with_file_only(&ws.0);
    let first = marked
        .phases
        .iter()
        .find(|p| p.name == "p-001-demo")
        .unwrap();
    assert_eq!(first.warning, "only a file, not in the database yet");
    assert_eq!(first.tasks.len(), 3);
    assert_eq!(marked.sprint.unwrap().id, "s-002-b");
}

#[test]
fn the_database_is_in_charge_only_when_the_workspace_says_so() {
    let ws = TempDir::new();
    assert!(!database_is_in_charge(&ws.0));
    for (text, expected) in [
        ("{\"authority\":\"store\"}", true),
        ("{\"authority\":\"files\"}", false),
        ("[]", false),
        ("{ broken", false),
    ] {
        ws.write(".factory/workspace.json", text);
        assert_eq!(database_is_in_charge(&ws.0), expected, "{text}");
    }
}
