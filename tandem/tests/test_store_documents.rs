use std::sync::Arc;

use serde_json::json;
use tandem::factory::redact::RedactContext;
use tandem::foundry::store::documents::{
    DocWriteOp, DocumentError, DocumentStore, ExpectedRevision, validate_doc_id,
};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, SurrealKvDb};

fn user(id: &str) -> Actor {
    Actor {
        kind: ActorKind::User,
        id: id.to_string(),
    }
}

fn op(id: &str, body: &str, expected: ExpectedRevision) -> DocWriteOp {
    DocWriteOp {
        id: id.to_string(),
        kind: DocumentKind::SpecTask,
        media_type: DocumentMediaType::Markdown,
        body: body.to_string(),
        meta: json!({}),
        expected,
    }
}

#[test]
fn rejects_unsafe_and_malicious_document_ids() {
    let long = "a".repeat(257);
    let bad_ids = [
        "",
        "/etc/passwd",
        "specs/a/",
        "../secret.md",
        "specs/../../secret.md",
        "specs/./a.md",
        "specs//a.md",
        "specs\\a.md",
        "C:/Windows/win.ini",
        "specs/a\0b.md",
        "specs/a\nb.md",
        "specs/a\rb.md",
        long.as_str(),
    ];
    for id in bad_ids {
        assert!(
            matches!(validate_doc_id(id), Err(DocumentError::InvalidId { .. })),
            "expected rejection for {id:?}"
        );
    }

    for good in [
        "specs/p-050-agent-workspace-package/t-001.md",
        "sprints/s-032-workspace-store/brd.html",
        "knowledgebase/README.md",
    ] {
        assert!(
            validate_doc_id(good).is_ok(),
            "unexpected error for {good:?}"
        );
    }
}

#[tokio::test]
async fn byte_for_byte_round_trip_preserves_crlf_no_trailing_newline_and_unicode() {
    let db = Arc::new(FakeFoundryDb::new());
    let store = DocumentStore::new(Repo::new(db));
    let body = "# 日本語タイトル\r\nLine two — café\r\nno trailing newline";
    let written = store
        .put(
            op("knowledgebase/exact.md", body, ExpectedRevision::New),
            user("alice"),
        )
        .await
        .unwrap();
    assert_eq!(written.record.revision, 1);
    assert_eq!(written.record.body, body);

    let read = store.get("knowledgebase/exact.md").await.unwrap().unwrap();
    assert_eq!(read.body, body);
    assert_eq!(read.body.as_bytes(), body.as_bytes());
}

#[tokio::test]
async fn stale_writes_are_refused_and_report_current_revision() {
    let store = DocumentStore::new(Repo::new(Arc::new(FakeFoundryDb::new())));
    store
        .put(op("specs/a.md", "v1", ExpectedRevision::New), user("alice"))
        .await
        .unwrap();
    store
        .put(
            op("specs/a.md", "v2", ExpectedRevision::Exact(1)),
            user("bob"),
        )
        .await
        .unwrap();

    let err = store
        .put(
            op("specs/a.md", "stale", ExpectedRevision::Exact(1)),
            user("carol"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            DocumentError::Conflict {
                expected: ExpectedRevision::Exact(1),
                current: Some(2),
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(store.get("specs/a.md").await.unwrap().unwrap().body, "v2");
}

#[tokio::test]
async fn concurrent_writers_on_same_revision_only_one_wins() {
    let store = DocumentStore::new(Repo::new(Arc::new(FakeFoundryDb::new())));
    store
        .put(
            op("specs/race.md", "v1", ExpectedRevision::New),
            user("init"),
        )
        .await
        .unwrap();

    let mut handles = Vec::new();
    for n in 0..16 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            store
                .put(
                    op(
                        "specs/race.md",
                        &format!("writer-{n}"),
                        ExpectedRevision::Exact(1),
                    ),
                    user(&format!("u-{n}")),
                )
                .await
        }));
    }
    let mut winners = 0;
    let mut conflicts = 0;
    for h in handles {
        match h.await.unwrap() {
            Ok(_) => winners += 1,
            Err(DocumentError::Conflict { .. }) => conflicts += 1,
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(conflicts, 15);
    assert_eq!(store.history("specs/race.md").await.unwrap().len(), 2);
}

#[tokio::test]
async fn delete_keeps_revisions_and_revert_restores_document() {
    let store = DocumentStore::new(Repo::new(Arc::new(FakeFoundryDb::new())));
    store
        .put(
            op("specs/p-1/t-1.md", "one\ntwo", ExpectedRevision::New),
            user("a"),
        )
        .await
        .unwrap();
    store
        .put(
            op("specs/p-1/t-1.md", "one\nthree", ExpectedRevision::Exact(1)),
            user("b"),
        )
        .await
        .unwrap();

    let diff = store.diff("specs/p-1/t-1.md", 1, 2).await.unwrap();
    assert!(diff.contains("-two") && diff.contains("+three"), "{diff}");

    let tomb = store
        .delete("specs/p-1/t-1.md", ExpectedRevision::Exact(2), user("c"))
        .await
        .unwrap();
    assert!(tomb.deleted);
    assert_eq!(tomb.revision, 3);
    assert!(store.get("specs/p-1/t-1.md").await.unwrap().is_none());
    assert_eq!(store.history("specs/p-1/t-1.md").await.unwrap().len(), 3);

    let restored = store
        .revert("specs/p-1/t-1.md", 1, ExpectedRevision::Exact(3), user("d"))
        .await
        .unwrap();
    assert_eq!(restored.record.revision, 4);
    assert!(!restored.record.deleted);
    assert_eq!(restored.record.body, "one\ntwo");
    assert_eq!(store.history("specs/p-1/t-1.md").await.unwrap().len(), 4);
}

#[tokio::test]
async fn move_and_atomic_batch_rollback() {
    let db = Arc::new(FakeFoundryDb::new());
    let store = DocumentStore::new(Repo::new(db.clone()));
    store
        .put(op("specs/a.md", "alpha", ExpectedRevision::New), user("a"))
        .await
        .unwrap();

    db.fail_next_apply();
    let res = store
        .batch(
            vec![
                op("specs/a.md", "alpha-2", ExpectedRevision::Exact(1)),
                op("specs/b.md", "beta", ExpectedRevision::New),
            ],
            user("a"),
        )
        .await;
    assert!(res.is_err());
    assert_eq!(
        store.get("specs/a.md").await.unwrap().unwrap().body,
        "alpha"
    );
    assert!(store.get("specs/b.md").await.unwrap().is_none());

    let moved = store
        .move_doc(
            "specs/a.md",
            "specs/moved.md",
            ExpectedRevision::Exact(1),
            ExpectedRevision::New,
            user("a"),
        )
        .await
        .unwrap();
    assert_eq!(moved.record.body, "alpha");
    assert!(store.get("specs/a.md").await.unwrap().is_none());
    assert_eq!(store.list_prefix("specs/", false).await.unwrap().len(), 1);
}

#[tokio::test]
async fn secret_findings_report_line_numbers_without_exposing_secret() {
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
    let store = DocumentStore::new(Repo::new(Arc::new(FakeFoundryDb::new()))).with_redaction(
        RedactContext::from_pairs([("API_KEY", "supersecretvalue123")]),
    );
    let body = format!("clean line\nkey = {secret}\nanother line\ntoken = supersecretvalue123");
    let outcome = store
        .put(
            op("knowledgebase/note.md", &body, ExpectedRevision::New),
            user("a"),
        )
        .await
        .unwrap();
    let lines: Vec<usize> = outcome.secret_findings.iter().map(|f| f.line).collect();
    assert_eq!(lines, vec![2, 4]);
    let serialized = serde_json::to_string(&outcome.secret_findings).unwrap();
    assert!(!serialized.contains(secret));
    assert!(!serialized.contains("supersecretvalue123"));
}

#[tokio::test]
async fn surreal_kv_document_store_round_trip() {
    let dir = std::env::temp_dir().join(format!("store_docs_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(SurrealKvDb::open(&dir).await.unwrap());
    let store = DocumentStore::new(Repo::new(db));
    let outcome = store
        .put(
            op(
                "specs/p-050/t-003.md",
                "hello\r\nworld",
                ExpectedRevision::New,
            ),
            user("alice"),
        )
        .await
        .unwrap();
    assert_eq!(outcome.record.revision, 1);
    assert_eq!(
        store
            .get("specs/p-050/t-003.md")
            .await
            .unwrap()
            .unwrap()
            .body,
        "hello\r\nworld"
    );
    assert_eq!(
        store.history("specs/p-050/t-003.md").await.unwrap().len(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}
