use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::DocumentStore;
use tandem::foundry::store::models::{Actor, ActorKind};
use tandem::foundry::store::repo::Repo;
use tandem::planning::StoreDocuments;
use tandem::planning::specs::{new_phase, new_task};
use tandem::planning::sprints::{
    add_phase, compute_rice, create_sprint, lock_sprint, unlock_sprint,
};
use tandem::sprint_cmd::{SprintAction, exec_sprint_action};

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
fn rice_validation_refuses_non_finite_and_negative_scores() {
    assert_eq!(compute_rice(10.0, 2.0, 0.8, 4.0).unwrap(), 4.0);
    assert!(compute_rice(-1.0, 2.0, 0.8, 4.0).is_err());
    assert!(compute_rice(10.0, 2.0, 0.8, 0.0).is_err());
    assert!(compute_rice(f64::NAN, 2.0, 0.8, 4.0).is_err());
    assert!(compute_rice(10.0, 5.0, 0.8, 4.0).is_err());
    assert!(compute_rice(10.0, 2.0, 0.3, 4.0).is_err());
}

#[tokio::test]
async fn locked_sprint_refuses_new_phase_without_hotfix_and_unlock_requires_confirm() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let docs = store_docs(&repo);
    let (phase_a, _) = new_phase(
        &docs,
        "alpha",
        false,
        "Alpha",
        "feature/alpha",
        "trunk",
        None,
        None,
        Some("not under test"),
    )
    .await
    .unwrap();
    let (phase_b, _) = new_phase(
        &docs,
        "beta",
        false,
        "Beta",
        "feature/beta",
        "trunk",
        None,
        None,
        Some("not under test"),
    )
    .await
    .unwrap();
    new_task(
        &docs,
        &phase_a,
        "Implement alpha",
        "New Feature",
        &[],
        &["a.rs".into()],
    )
    .await
    .unwrap();

    let sprint = create_sprint(
        &docs,
        "demo",
        "Demo Sprint",
        "2027-01-01",
        "2027-01-14",
        10.0,
    )
    .await
    .unwrap();
    assert_eq!(sprint.sprint, "s-001-demo");

    add_phase(
        &docs,
        Some("s-001"),
        &phase_a,
        "Must Have",
        10.0,
        2.0,
        0.8,
        4.0,
        false,
        None,
    )
    .await
    .unwrap();
    lock_sprint(&docs, Some("s-001"), Some("freeze"))
        .await
        .unwrap();

    assert!(
        add_phase(
            &docs,
            Some("s-001"),
            &phase_b,
            "Should Have",
            10.0,
            1.0,
            0.8,
            2.0,
            false,
            None
        )
        .await
        .is_err()
    );
    assert!(
        add_phase(
            &docs,
            Some("s-001"),
            &phase_b,
            "Should Have",
            10.0,
            1.0,
            0.8,
            2.0,
            true,
            Some("prod bug"),
        )
        .await
        .is_ok()
    );

    assert!(
        unlock_sprint(&docs, Some("s-001"), false, "need change")
            .await
            .is_err()
    );
    assert!(
        unlock_sprint(&docs, Some("s-001"), true, "   ")
            .await
            .is_err()
    );
    let unlocked = unlock_sprint(&docs, Some("s-001"), true, "re-scope")
        .await
        .unwrap();
    assert_eq!(unlocked.status, "open");

    let (next, code) = exec_sprint_action(
        &SprintAction::NextWork {
            sprint: Some("s-001".into()),
        },
        &repo,
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(next["next_phase"], phase_a);
    assert_eq!(next["next_task"], "t-001");
}

#[test]
fn unlock_cli_refuses_agent_terminal_env() {
    let exe = env!("CARGO_BIN_EXE_tandem");
    let output = std::process::Command::new(exe)
        .args([
            "sprint",
            "unlock",
            "s-001",
            "--confirm",
            "--reason",
            "agent try",
        ])
        .env("TANDEM_ROLE", "coder")
        .env("TANDEM_WORKSPACE", std::env::temp_dir())
        .output()
        .unwrap();
    assert!(!output.status.success());
}
