use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{Actor, ActorKind};
use tandem::foundry::store::repo::Repo;
use tandem::spec_cmd::{SpecAction, exec_spec_action, replace_section};

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    }
}

#[test]
fn replace_section_updates_target_heading_without_touching_others() {
    let body = "# Task\n\n## Description\nOld\n\n## Objectives\n- [ ] Keep me\n";
    let updated = replace_section(body, "Description", "New text");
    assert!(updated.contains("New text"));
    assert!(!updated.contains("Old"));
    assert!(updated.contains("- [ ] Keep me"));
}

#[tokio::test]
async fn spec_cli_end_to_end_over_fake_store() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));

    let (created, code) = exec_spec_action(
        &SpecAction::NewPhase {
            repo: Some("demo".to_string()),
            multi: false,
            title: "Demo".to_string(),
            branch: "feature/demo".to_string(),
            target: "trunk".to_string(),
            pattern: None,
            pattern_source: None,
            no_fresh_start: Some("not under test".to_string()),
        },
        &repo,
        user(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(created["phase"], "p-001-demo");

    let (task, code) = exec_spec_action(
        &SpecAction::NewTask {
            phase: "p-001-demo".to_string(),
            title: "Add feature".to_string(),
            task_type: "New Feature".to_string(),
            depends: vec![],
            paths: vec!["src/a.rs".to_string()],
        },
        &repo,
        user(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(task["task"], "t-001");

    let (listed, code) = exec_spec_action(&SpecAction::List, &repo, user())
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(listed["phases"].as_array().unwrap().len(), 1);

    let (waves, code) = exec_spec_action(
        &SpecAction::Waves {
            phase: "p-001-demo".to_string(),
            max_parallel: 3,
            write: true,
        },
        &repo,
        user(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(waves["order"].as_array().unwrap().len(), 2);

    let (hist, code) = exec_spec_action(
        &SpecAction::History {
            id: "specs/p-001-demo/impl.md".to_string(),
        },
        &repo,
        user(),
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert!(hist["revisions"].as_array().unwrap().len() >= 2);
}

#[test]
fn edit_command_refuses_agent_terminal_env() {
    let workspace = std::env::temp_dir().join(format!("tandem-test-edit-{}", std::process::id()));
    std::fs::create_dir_all(&workspace).unwrap();
    let exe = env!("CARGO_BIN_EXE_tandem");
    let output = std::process::Command::new(exe)
        .args(["spec", "edit", "specs/p-001/t-001.md"])
        .env("TANDEM_ROLE", "coder")
        .env("TANDEM_WORKSPACE", &workspace)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let started: Vec<_> = std::fs::read_dir(&workspace).unwrap().collect();
    std::fs::remove_dir_all(&workspace).unwrap();
    assert!(started.is_empty(), "it refuses before it starts the store");
}
