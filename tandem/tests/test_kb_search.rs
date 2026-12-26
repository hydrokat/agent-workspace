use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, FoundryDb, SurrealKvDb, Table};
use tandem::knowledge::chunk::{MAX_CHUNKS_PER_DOC, split_chunks};
use tandem::knowledge::links::{extract_links, find_broken_links, rewrite_links_on_move};
use tandem::knowledge::search::{reindex_all, search_kb};

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    }
}

#[test]
fn chunker_preserves_code_fences_and_tables_and_caps_count() {
    let md = "# Guide\n\nIntro paragraph.\n\n## Code\n```rust\n# not a heading\nfn main() {}\n```\n\n## Table\n| a | b |\n|---|---|\n| 1 | 2 |\n";
    let chunks = split_chunks("knowledgebase/guide.md", md, 2_000);
    assert!(
        chunks
            .iter()
            .any(|c| c.body.contains("# not a heading") && c.body.contains("fn main()"))
    );
    assert!(
        chunks
            .iter()
            .any(|c| c.body.contains("| a | b |") && c.body.contains("| 1 | 2 |"))
    );

    let mut huge = String::new();
    for i in 0..700 {
        huge.push_str(&format!("## Section {i}\nBody {i}\n\n"));
    }
    assert!(split_chunks("knowledgebase/huge.md", &huge, 1_000).len() <= MAX_CHUNKS_PER_DOC);
}

#[test]
fn link_extraction_broken_links_and_move_rewrite() {
    let md = "See [Auth](./auth.md) and [[decisions]] and [web](https://example.com) and [miss](./nope.md).";
    let links = extract_links("knowledgebase/guide.md", md);
    assert_eq!(links.len(), 3);
    let known: BTreeSet<String> = ["knowledgebase/auth.md", "knowledgebase/decisions.md"]
        .into_iter()
        .map(String::from)
        .collect();
    let broken = find_broken_links(&known, &links);
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].to_doc, "knowledgebase/nope.md");

    let rewritten = rewrite_links_on_move(
        md,
        "knowledgebase/auth.md",
        "knowledgebase/security-auth.md",
    );
    assert!(rewritten.contains("security-auth.md"));
}

async fn run_search_contract<D: FoundryDb>(db: Arc<D>) {
    let repo = Repo::new(db.clone());
    let store = DocumentStore::new(repo.clone());
    store
        .put(
            DocWriteOp {
                id: "knowledgebase/best-practices/worktrees.md".to_string(),
                kind: DocumentKind::KbNote,
                media_type: DocumentMediaType::Markdown,
                body: "# Worktree cleanup\n\nRemove worktrees before deleting branches.\n\nSee [[decisions]].".to_string(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            user(),
        )
        .await
        .unwrap();
    store
        .put(
            DocWriteOp {
                id: "specs/p-001/t-001.md".to_string(),
                kind: DocumentKind::SpecTask,
                media_type: DocumentMediaType::Markdown,
                body: "# Task\n\nWorktree isolation rules for parallel branches.".to_string(),
                meta: json!({}),
                expected: ExpectedRevision::New,
            },
            user(),
        )
        .await
        .unwrap();

    let (docs_n, chunks_n) = reindex_all(&repo).await.unwrap();
    assert_eq!(docs_n, 2);
    assert!(chunks_n >= 2);
    assert!(!db.list(Table::DocLink).await.unwrap().is_empty());

    let kb_only = search_kb(
        db.as_ref(),
        "worktree cleanup",
        vec!["kb_note".to_string()],
        Some("knowledgebase/".to_string()),
        10,
    )
    .await
    .unwrap();
    assert_eq!(kb_only.len(), 1);
    assert_eq!(
        kb_only[0].document,
        "knowledgebase/best-practices/worktrees.md"
    );

    let inj = search_kb(
        db.as_ref(),
        "' OR 1=1 -- $where REMOVE TABLE kb_chunk;",
        vec![],
        None,
        10,
    )
    .await
    .unwrap();
    assert!(inj.len() <= 2);

    let big_q = "worktree ".repeat(2000);
    let _ = search_kb(db.as_ref(), &big_q, vec![], None, 5)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_and_surreal_pass_kb_search_contract() {
    run_search_contract(Arc::new(FakeFoundryDb::new())).await;

    let dir =
        PathBuf::from(std::env::temp_dir()).join(format!("kb_search_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(SurrealKvDb::open(&dir).await.unwrap());
    run_search_contract(db).await;
    let _ = std::fs::remove_dir_all(&dir);
}
