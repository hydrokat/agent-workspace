use std::fs;
use std::process::Command;
use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::planning::branches::check_all_branches;

fn git(cwd: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn temp_repo(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tandem-branches-{label}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "trunk"]);
    git(&dir, &["config", "user.name", "Test"]);
    git(&dir, &["config", "user.email", "test@local"]);
    dir
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    }
}

#[tokio::test]
async fn classifies_in_store_older_copy_missing_conflict_and_other_project() {
    let dir = temp_repo("classify");
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let store = DocumentStore::new(repo.clone());

    store
        .put(
            DocWriteOp {
                id: "knowledgebase/guidelines/a.md".to_string(),
                kind: DocumentKind::KbNote,
                media_type: DocumentMediaType::Markdown,
                body: "# A v1\n".to_string(),
                meta: serde_json::json!({}),
                expected: ExpectedRevision::New,
            },
            user(),
        )
        .await
        .unwrap();
    store
        .put(
            DocWriteOp {
                id: "knowledgebase/guidelines/a.md".to_string(),
                kind: DocumentKind::KbNote,
                media_type: DocumentMediaType::Markdown,
                body: "# A v2\n".to_string(),
                meta: serde_json::json!({}),
                expected: ExpectedRevision::Exact(1),
            },
            user(),
        )
        .await
        .unwrap();

    fs::create_dir_all(dir.join("knowledgebase/guidelines")).unwrap();
    fs::write(dir.join("knowledgebase/guidelines/a.md"), "# A v1\n").unwrap();
    fs::write(
        dir.join("knowledgebase/guidelines/missing.md"),
        "# Missing\n",
    )
    .unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "trunk"]);

    git(&dir, &["checkout", "-q", "-b", "feature/conflict"]);
    fs::write(
        dir.join("knowledgebase/guidelines/a.md"),
        "# A conflicting\n",
    )
    .unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "conflict"]);

    git(&dir, &["checkout", "-q", "--orphan", "other-project"]);
    git(&dir, &["rm", "-rf", "-q", "."]);
    fs::create_dir_all(dir.join("specs/p-999-unrelated")).unwrap();
    fs::write(dir.join("specs/p-999-unrelated/impl.md"), "# Unrelated\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "other"]);

    git(&dir, &["checkout", "-q", "trunk"]);

    let report = check_all_branches(&dir, &repo).await.unwrap();
    assert_eq!(report.branches_checked, 3);
    assert!(report.older_copies >= 1, "{report:?}");
    assert!(
        report
            .missing
            .iter()
            .any(|m| m.path == "knowledgebase/guidelines/missing.md"),
        "{report:?}"
    );
    assert!(
        report
            .conflicts
            .iter()
            .any(|c| c.path == "knowledgebase/guidelines/a.md"),
        "{report:?}"
    );
    assert!(
        report.other_project_branches.contains_key("other-project"),
        "{report:?}"
    );
    assert!(!report.is_clean());

    let _ = fs::remove_dir_all(&dir);
}
