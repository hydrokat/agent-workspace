use std::sync::Arc;

use tandem::factory::redact::RedactContext;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{Actor, ActorKind};
use tandem::foundry::store::repo::Repo;
use tandem::kb_cmd::{KbAction, exec_kb_action};

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    }
}

#[tokio::test]
async fn kb_add_append_move_search_lint_readme_and_redaction() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
    let redaction = RedactContext::from_pairs([("KEY", "supersecretvalue123")]);

    let (added, _, code) = exec_kb_action(
        &KbAction::Add {
            category: "best-practices".to_string(),
            slug: "worktrees".to_string(),
            title: "Worktree Isolation".to_string(),
        },
        &repo,
        user(),
        &redaction,
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(added["id"], "knowledgebase/best-practices/worktrees.md");

    let dup = exec_kb_action(
        &KbAction::Add {
            category: "best-practices".to_string(),
            slug: "worktrees".to_string(),
            title: "Duplicate".to_string(),
        },
        &repo,
        user(),
        &redaction,
    )
    .await;
    assert!(dup.is_err());

    let (_, _, code) = exec_kb_action(
        &KbAction::Append {
            id: "best-practices/worktrees.md".to_string(),
            text: format!("Always isolate worktrees; never commit {secret}."),
        },
        &repo,
        user(),
        &redaction,
    )
    .await
    .unwrap();
    assert_eq!(code, 0);

    let (shown, text, _) = exec_kb_action(
        &KbAction::Show {
            id: "best-practices/worktrees.md".to_string(),
        },
        &repo,
        user(),
        &redaction,
    )
    .await
    .unwrap();
    assert!(!text.contains(secret));
    assert!(!shown.to_string().contains(secret));

    let (hits, _, _) = exec_kb_action(
        &KbAction::Search {
            query: "worktree".to_string(),
            kind: vec![],
            category: Some("best-practices".to_string()),
            limit: 5,
        },
        &repo,
        user(),
        &redaction,
    )
    .await
    .unwrap();
    let hit_arr = hits["hits"].as_array().unwrap();
    assert!(!hit_arr.is_empty());
    assert!(
        hit_arr
            .iter()
            .all(|h| h["document"] == "knowledgebase/best-practices/worktrees.md")
    );
    assert!(!hits.to_string().contains(secret));

    let (readme, _, _) =
        exec_kb_action(&KbAction::Readme { write: true }, &repo, user(), &redaction)
            .await
            .unwrap();
    assert!(
        readme["readme"]
            .as_str()
            .unwrap()
            .contains("Worktree Isolation")
    );

    let (hist, hist_text, _) = exec_kb_action(
        &KbAction::History {
            id: "best-practices/worktrees.md".to_string(),
        },
        &repo,
        user(),
        &redaction,
    )
    .await
    .unwrap();
    assert_eq!(hist["revisions"].as_array().unwrap().len(), 2);
    assert!(hist_text.contains("alice"));
    assert!(!hist.to_string().contains(secret));

    let (lint, _, code) = exec_kb_action(&KbAction::Lint, &repo, user(), &redaction)
        .await
        .unwrap();
    assert_eq!(code, 0, "{lint}");
}
