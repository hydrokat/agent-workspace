use std::collections::BTreeMap;
use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::backup::create_backup;
use tandem::foundry::store::documents::DocumentStore;
use tandem::foundry::store::models::{Actor, ActorKind};
use tandem::foundry::store::repo::Repo;
use tandem::planning::html::{
    ALL_HTML_DOCS, apply_sprint_cleanup, close_sprint, escape_html, html_problems,
    plan_sprint_cleanup, render_sprint_html,
};
use tandem::planning::specs::new_phase;
use tandem::planning::sprints::{add_phase, create_sprint};
use tandem::planning::{Documents, StoreDocuments};

fn store_docs(repo: &Repo<FakeFoundryDb>) -> StoreDocuments<FakeFoundryDb> {
    StoreDocuments::new(
        DocumentStore::new(repo.clone()),
        Actor {
            kind: ActorKind::User,
            id: "alice".to_string(),
        },
    )
}

#[test]
fn xss_payloads_are_escaped_in_all_five_templates() {
    let payload = "<script>alert('xss')</script><img src=x onerror=alert(1)>";
    let escaped = escape_html(payload);
    assert!(!escaped.contains('<') && !escaped.contains('>'));
    assert!(escaped.contains("&lt;script&gt;") && escaped.contains("&lt;img"));

    let model = tandem::planning::sprints::parse_sprint_md(
        "s-001-xss",
        &format!("# Sprint s-001: {payload}\n- **Status**: closed\n"),
        vec![],
    );
    for (name, _) in ALL_HTML_DOCS {
        let html = render_sprint_html(name, &model, &BTreeMap::new()).unwrap();
        assert!(!html.contains("<script>alert"), "{name} leaked script tag");
        let problems = html_problems(name, &html);
        assert!(
            problems.iter().all(|p| p.code != "script-tag"),
            "{name}: {problems:?}"
        );
    }

    assert!(!html_problems("bad.html", "<script>alert(1)</script>").is_empty());
    assert!(!html_problems("bad.html", "<a href=\"javascript:void(0)\">x</a>").is_empty());
}

#[tokio::test]
async fn cleanup_requires_closed_sprint_and_verified_backup_and_keeps_revisions() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let docs = store_docs(&repo);
    let (phase, _) = new_phase(
        &docs,
        "old",
        false,
        "Old Phase",
        "feature/old",
        "trunk",
        None,
        None,
        Some("not under test"),
    )
    .await
    .unwrap();
    create_sprint(&docs, "old", "Old Sprint", "2026-10-01", "2026-10-14", 10.0)
        .await
        .unwrap();
    add_phase(
        &docs,
        Some("s-001"),
        &phase,
        "Must Have",
        10.0,
        2.0,
        0.8,
        2.0,
        false,
        None,
    )
    .await
    .unwrap();

    assert!(plan_sprint_cleanup(&docs, "s-001").await.is_err());

    close_sprint(&docs, Some("s-001"), false).await.unwrap();
    let plan = plan_sprint_cleanup(&docs, "s-001").await.unwrap();
    assert!(plan.phases.contains(&phase));
    assert!(!plan.documents.is_empty());

    let missing_bak = std::env::temp_dir().join("nonexistent-tandem-backup.json");
    assert!(
        apply_sprint_cleanup(&docs, &plan, &missing_bak)
            .await
            .is_err()
    );

    let bak_dir = std::env::temp_dir().join(format!("cleanup_bak_{}", uuid::Uuid::new_v4()));
    let info = create_backup(&repo, &bak_dir).await.unwrap();
    apply_sprint_cleanup(&docs, &plan, &info.path)
        .await
        .unwrap();

    let log = docs.get("sprints/cleanup-log.md").await.unwrap().unwrap();
    assert!(log.contains("s-001-old") && log.contains(&phase), "{log}");

    let store = DocumentStore::new(repo);
    assert!(
        store
            .get("sprints/s-001-old/sprint.md")
            .await
            .unwrap()
            .is_none()
    );
    let revs = store.history("sprints/s-001-old/sprint.md").await.unwrap();
    assert!(revs.len() >= 2, "revisions must remain after cleanup");
    let _ = std::fs::remove_dir_all(&bak_dir);
}
