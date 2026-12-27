use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::DocumentStore;
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::planning::specs::{
    check_branch, check_slug, clean_line, deleted_phase_numbers, lint_phase, list_phases,
    new_phase, new_task, next_phase_number, parse_archive, parse_phase, set_task_status,
};
use tandem::planning::waves::plan_waves;
use tandem::planning::{DocOp, Documents, PlanningError, StoreDocuments, group_by_dir};

fn store_docs() -> StoreDocuments<FakeFoundryDb> {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    StoreDocuments::new(
        DocumentStore::new(repo),
        Actor {
            kind: ActorKind::User,
            id: "alice".to_string(),
        },
    )
}

#[test]
fn rejects_unsafe_slugs_titles_and_branches() {
    assert!(check_slug("agent-workspace").is_ok());
    assert!(check_slug("../evil").is_err());
    assert!(check_slug("BadSlug").is_err());

    assert!(clean_line("Safe title", "title", 120).is_ok());
    assert!(clean_line("line1\nline2", "title", 120).is_err());
    assert!(clean_line("", "title", 120).is_err());

    assert!(check_branch("feature/workspace-store", "branch").is_ok());
    assert!(check_branch("feature/../escape", "branch").is_err());
    assert!(check_branch("bad branch", "branch").is_err());
}

#[tokio::test]
async fn new_phase_and_new_task_insert_before_delivery_atomically() {
    let docs = store_docs();
    let (phase_dir, files) = new_phase(
        &docs,
        "demo",
        false,
        "Demo Phase",
        "feature/demo",
        "trunk",
        None,
        None,
        Some("not under test"),
    )
    .await
    .unwrap();
    assert_eq!(phase_dir, "p-001-demo");
    assert_eq!(files, vec!["impl.md", "t-001.md"]);

    let (dir, task_id, new_del) = new_task(
        &docs,
        &phase_dir,
        "Build API",
        "New Feature",
        &[],
        &["src/api.rs".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(dir, "p-001-demo");
    assert_eq!(task_id, "t-001");
    assert_eq!(new_del.as_deref(), Some("t-002"));

    let entries = docs.list_prefix("specs/p-001-demo/").await.unwrap();
    let file_map = group_by_dir(entries, "specs").remove("p-001-demo").unwrap();
    let phase = parse_phase("p-001-demo", &file_map);
    assert_eq!(phase.tasks.len(), 2);
    assert_eq!(phase.tasks[0].id, "t-001");
    assert_eq!(phase.tasks[0].title.as_deref(), Some("Build API"));
    assert_eq!(phase.tasks[1].id, "t-002");
    assert_eq!(phase.tasks[1].task_type.as_deref(), Some("Delivery"));

    let err = set_task_status(&docs, "p-001-demo", "t-001", "Done")
        .await
        .unwrap_err();
    assert!(matches!(err, PlanningError::Refused(_)), "{err}");

    let (from, to, _) = set_task_status(&docs, "p-001-demo", "t-001", "In Progress")
        .await
        .unwrap();
    assert_eq!((from.as_str(), to.as_str()), ("Pending", "In Progress"));
}

#[tokio::test]
async fn reserved_deleted_phase_numbers_and_archives_are_respected() {
    let docs = store_docs();
    let nums = deleted_phase_numbers(
        "| 2026-12-20 | phase | p-012-old | pruned |\n| 2026-12-21 | sprint | s-001-a | pruned |\n",
    );
    assert_eq!(nums, vec![12]);
    docs.apply(vec![tandem::planning::DocOp::Put {
        id: "sprints/cleanup-log.md".to_string(),
        kind: tandem::foundry::store::models::DocumentKind::Other,
        media_type: tandem::foundry::store::models::DocumentMediaType::Markdown,
        body: "| 2026-12-20 | phase | p-012-old | pruned |\n".to_string(),
    }])
    .await
    .unwrap();
    assert_eq!(next_phase_number(&docs).await.unwrap(), 13);

    docs.apply(vec![tandem::planning::DocOp::Put {
        id: "specs/compiled/completed.md".to_string(),
        kind: tandem::foundry::store::models::DocumentKind::SpecIndex,
        media_type: tandem::foundry::store::models::DocumentMediaType::Markdown,
        body: "## p-003-legacy-done — Finished\n| t-001 | Ship | Done |\n".to_string(),
    }])
    .await
    .unwrap();
    let parsed = parse_archive("## p-003-legacy-done — Finished\n| t-001 | Ship | Done |\n");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].dir, "p-003-legacy-done");

    let list = list_phases(&docs).await.unwrap();
    assert!(
        list.iter()
            .any(|p| p.archived && p.dir == "p-003-legacy-done")
    );
}

#[test]
fn lint_detects_missing_sections_and_unrendered_fields() {
    let mut files = BTreeMap::new();
    files.insert(
        "impl.md".to_string(),
        "# Implementation Plan: Broken\n\n## Tasks\n- [ ] t-001: {{title}}\n".to_string(),
    );
    let report = lint_phase("p-001-broken", &files).unwrap();
    assert!(!report.ok);
    assert!(report.problems.iter().any(|p| p.code == "unrendered-field"));
    assert!(report.problems.iter().any(|p| p.code == "missing-section"));
    assert!(report.problems.iter().any(|p| p.code == "delivery-missing"));

    assert!(lint_phase("phase-001-old", &files).is_err());
}

#[test]
fn waves_detects_cycles_conflicts_and_scales_to_500_tasks() {
    let make_task = |id: &str, deps: &[&str], paths: &[&str]| {
        let deps_md = if deps.is_empty() {
            "- None".to_string()
        } else {
            deps.iter()
                .map(|d| format!("- {d}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let paths_md = paths
            .iter()
            .map(|p| format!("- `{p}`"))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "# {id}: Task {id}\n\n## Requirement Classification\n- **Type**: New Feature\n\n## Objectives\n- [ ] Done\n\n## Affected Paths\n{paths_md}\n\n## Depends On\n{deps_md}\n\n## Testing (TDD)\n- [ ] Pass\n\n## Security\n- [ ] Ok\n\n## Status\n- [ ] Pending\n"
        )
    };

    let mut cyc = BTreeMap::new();
    cyc.insert(
        "impl.md".to_string(),
        "# Implementation Plan: Cycle\n\n## Timeline\n- **t-001**: A (Pending)\n- **t-002**: B (Pending)\n\n## Tasks\n- [ ] t-001: [New Feature] A\n- [ ] t-002: [New Feature] B\n".to_string(),
    );
    cyc.insert(
        "t-001.md".to_string(),
        make_task("t-001", &["t-002"], &["a.rs"]),
    );
    cyc.insert(
        "t-002.md".to_string(),
        make_task("t-002", &["t-001"], &["b.rs"]),
    );
    let cyc_phase = parse_phase("p-001-cyc", &cyc);
    assert!(
        plan_waves(
            &cyc_phase,
            3,
            &[],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new()
        )
        .is_err()
    );

    let mut conflict = BTreeMap::new();
    conflict.insert(
        "impl.md".to_string(),
        "# Implementation Plan: Conflict\n\n## Timeline\n- **t-001**: A (Pending)\n- **t-002**: B (Pending)\n\n## Tasks\n- [ ] t-001: [New Feature] A\n- [ ] t-002: [New Feature] B\n".to_string(),
    );
    conflict.insert(
        "t-001.md".to_string(),
        make_task("t-001", &[], &["src/shared.rs"]),
    );
    conflict.insert(
        "t-002.md".to_string(),
        make_task("t-002", &[], &["src/shared.rs"]),
    );
    let plan = plan_waves(
        &parse_phase("p-001-conf", &conflict),
        3,
        &[],
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(plan.waves, vec![vec!["t-001"], vec!["t-002"]]);

    let mut big = BTreeMap::new();
    let mut tl = String::new();
    let mut tk = String::new();
    for i in 1..=500 {
        let id = format!("t-{i:03}");
        tl.push_str(&format!("- **{id}**: Task {id} (Pending)\n"));
        tk.push_str(&format!("- [ ] {id}: [New Feature] Task {id}\n"));
        big.insert(
            format!("{id}.md"),
            make_task(&id, &[], &[&format!("src/m{i}.rs")]),
        );
    }
    big.insert(
        "impl.md".to_string(),
        format!("# Implementation Plan: Big\n\n## Timeline\n{tl}\n## Tasks\n{tk}"),
    );
    let big_plan = plan_waves(
        &parse_phase("p-001-big", &big),
        8,
        &[],
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(big_plan.order.len(), 500);
}

async fn fresh_phase(docs: &StoreDocuments<FakeFoundryDb>) -> String {
    let (dir, files) = new_phase(
        docs,
        "demo",
        false,
        "Demo",
        "feature/demo",
        "trunk",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(files, vec!["impl.md", "t-001.md", "t-002.md"]);
    for name in ["a", "b"] {
        let paths = [format!("src/{name}.rs")];
        new_task(docs, &dir, name, "Enhancement", &[], &paths)
            .await
            .unwrap();
    }
    dir
}

async fn phase_files(docs: &StoreDocuments<FakeFoundryDb>, dir: &str) -> BTreeMap<String, String> {
    let entries = docs.list_prefix(&format!("specs/{dir}/")).await.unwrap();
    group_by_dir(entries, "specs").remove(dir).unwrap()
}

fn waves_of(dir: &str, files: &BTreeMap<String, String>) -> tandem::planning::waves::WavePlan {
    let none = BTreeSet::new();
    plan_waves(&parse_phase(dir, files), 3, &[], &none, &none, &none).unwrap()
}

#[tokio::test]
async fn a_phase_starts_with_a_fresh_start_that_every_other_task_waits_for() {
    let docs = store_docs();
    let dir = fresh_phase(&docs).await;
    let files = phase_files(&docs, &dir).await;
    let phase = parse_phase(&dir, &files);
    let types: Vec<_> = phase.tasks.iter().map(|t| t.task_type.as_deref()).collect();
    assert_eq!(
        types,
        [
            Some("Fresh Start"),
            Some("Enhancement"),
            Some("Enhancement"),
            Some("Delivery")
        ]
    );
    let plan = waves_of(&dir, &files);
    assert_eq!(
        plan.waves,
        [vec!["t-001"], vec!["t-002", "t-003"], vec!["t-004"]]
    );
    assert_eq!(plan.tasks["t-001"].reasons, ["fresh-start:first"]);

    for status in ["In Progress", "In Review", "Done"] {
        let refused = set_task_status(&docs, &dir, "t-002", status).await;
        assert!(matches!(refused, Err(PlanningError::Refused(_))));
    }
    set_task_status(&docs, &dir, "t-001", "Blocked")
        .await
        .unwrap();
    let held = waves_of(&dir, &phase_files(&docs, &dir).await);
    assert!(held.waves.is_empty());
    assert_eq!(held.held, ["t-002", "t-003", "t-004"]);
}

#[tokio::test]
async fn the_fresh_start_is_done_only_with_a_passing_result() {
    let docs = store_docs();
    let dir = fresh_phase(&docs).await;
    let id = format!("specs/{dir}/t-001.md");
    let ticked = docs
        .get(&id)
        .await
        .unwrap()
        .unwrap()
        .replace("- [ ]", "- [x]")
        .replace("- [x] Pending", "- [ ] Pending");
    let passed = "- **Result** (`demo`): Passed on 2026-12-27";
    for (result, allowed) in [
        ("- Not run yet".to_string(), false),
        (passed.replace("Passed", "Failed"), false),
        ("- **Result** (`demo`):".to_string(), false),
        (format!("{passed}\n- **Result** (`web`): Failed"), false),
        (format!("{passed}\n  - `.`: `npm ci` passed (3 s)"), true),
    ] {
        docs.apply(vec![DocOp::Put {
            id: id.clone(),
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: ticked.replace("- Not run yet", &result),
        }])
        .await
        .unwrap();
        let outcome = set_task_status(&docs, &dir, "t-001", "Done").await;
        assert_eq!(outcome.is_ok(), allowed, "{result}: {outcome:?}");
    }
    set_task_status(&docs, &dir, "t-002", "In Progress")
        .await
        .unwrap();
}

#[tokio::test]
async fn lint_wants_the_planned_fresh_start_first() {
    let codes = |files: &BTreeMap<String, String>| -> Vec<String> {
        let report = lint_phase("p-001-demo", files).unwrap();
        report.problems.into_iter().map(|p| p.code).collect()
    };
    let docs = store_docs();
    let dir = fresh_phase(&docs).await;
    let files = phase_files(&docs, &dir).await;
    assert!(!codes(&files).iter().any(|c| c.starts_with("fresh-start")));
    assert!(files["impl.md"].contains("## Fresh Start\n- **Task**: `t-001`"));

    let mut missing = files.clone();
    for name in ["impl.md", "t-001.md"] {
        let text = files[name].replace("Fresh Start: Clean, Rebuild, Test", "Something");
        missing.insert(name.to_string(), text);
    }
    assert!(codes(&missing).contains(&"fresh-start-missing".to_string()));
    let older = missing["impl.md"].replace("## Fresh Start\n", "## Older Notes\n");
    missing.insert("impl.md".to_string(), older);
    assert!(!codes(&missing).iter().any(|c| c.starts_with("fresh-start")));

    let mut late = files.clone();
    late.insert(
        "t-005.md".to_string(),
        files["t-001.md"].replace("# t-001", "# t-005"),
    );
    assert!(codes(&late).contains(&"fresh-start-not-first".to_string()));

    let (left_out, names) = new_phase(
        &docs,
        "demo",
        false,
        "Demo",
        "feature/demo",
        "trunk",
        None,
        None,
        Some("the Foundry uses new worktrees"),
    )
    .await
    .unwrap();
    assert_eq!(names, vec!["impl.md", "t-001.md"]);
    let text = &phase_files(&docs, &left_out).await["impl.md"];
    assert!(text.contains("- **Task**: None — the Foundry uses new worktrees"));
}
