#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::Runtime;
use tandem::foundry::tui::personas::{
    DEFAULT_ROLES, DwarfMood, MAX_NAME_CHARS, PersonaOverrides, assign_persona, badge_lines,
    compute_mood,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path =
            PathBuf::from("/tmp").join(format!("fp-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn none() -> PersonaOverrides {
    PersonaOverrides::default()
}

#[test]
fn every_default_role_gets_its_dwarven_role_and_a_name_of_its_own() {
    let expected = [
        ("orchestrator", "Guildmaster"),
        ("backend developer", "Forge Master"),
        ("api engineer", "Runesmith"),
        ("frontend developer", "Stonewright"),
        ("planner", "Guild Chronicler"),
        ("qa engineer", "Tunnel Scout"),
        ("integrator / qa", "Gate Warden"),
    ];
    assert_eq!(DEFAULT_ROLES.len(), expected.len());
    let mut names = BTreeSet::new();
    for (index, (tech, dwarven)) in expected.into_iter().enumerate() {
        assert_eq!(DEFAULT_ROLES[index], tech);
        let persona = assign_persona(index as u32, tech, &none());
        assert_eq!(persona.dwarf_role, dwarven);
        assert_eq!(persona.tech_role, tech);
        assert!(names.insert(persona.dwarf_name.clone()), "{persona:?}");
        assert_eq!(persona, assign_persona(index as u32, tech, &none()));
    }
}

#[test]
fn names_stay_unique_past_the_end_of_the_roster() {
    let names: BTreeSet<String> = (0..45)
        .map(|i| assign_persona(i, "backend developer", &none()).dwarf_name)
        .collect();
    assert_eq!(names.len(), 45);
}

#[test]
fn the_technical_role_is_on_its_own_line_under_the_dwarven_role() {
    let persona = assign_persona(1, "backend developer", &none());
    let [first, second] = badge_lines(&persona, 60);
    assert!(first.contains("Urist Ironbeard · Forge Master"), "{first}");
    assert!(
        second.trim_start().starts_with("└ backend developer"),
        "{second}"
    );

    let [first, second] = badge_lines(&persona, 24);
    assert!(first.contains("Urist · Forge Master"), "{first}");
    assert!(!first.contains("Ironbeard"), "{first}");
    assert!(second.contains("└ backend dev"), "{second}");
}

#[test]
fn custom_persona_name_sanitized_and_length_capped() {
    let overrides = PersonaOverrides::parse(&format!(
        "[slots.1]\nname = \"\\u001b]0;owned\\u0007Mim\\nthe {}\"\nrole = \"\\u001b[31mTinker\\u001b[0m\"\n",
        "x".repeat(80)
    ))
    .unwrap();
    let persona = assign_persona(1, "backend developer", &overrides);
    assert!(persona.dwarf_name.starts_with("Mim the x"), "{persona:?}");
    assert_eq!(persona.dwarf_name.chars().count(), MAX_NAME_CHARS);
    assert_eq!(persona.dwarf_role, "Tinker");
    assert!(!persona.dwarf_name.chars().any(char::is_control));

    let blank = PersonaOverrides::parse("[slots.1]\nname = \"   \"\n").unwrap();
    assert_eq!(
        assign_persona(1, "backend developer", &blank).dwarf_name,
        "Urist Ironbeard"
    );
    assert!(PersonaOverrides::parse("[slots.1]\ncommand = \"sh\"\n").is_err());
}

#[test]
fn mood_follows_the_job_without_asking_a_model() {
    assert_eq!(compute_mood(0, 0, false), DwarfMood::Upbeat);
    assert_eq!(compute_mood(0, 2, false), DwarfMood::Proud);
    assert_eq!(compute_mood(1, 2, false), DwarfMood::Determined);
    assert_eq!(compute_mood(3, 2, false), DwarfMood::Weary);
    assert_eq!(compute_mood(3, 0, true), DwarfMood::Relieved);
    assert_eq!(DwarfMood::Weary.as_str(), "weary");
}

#[tokio::test]
async fn the_first_start_seeds_the_roster_once_with_the_users_names() {
    let tmp = TempDir::new();
    fs::create_dir_all(tmp.0.join(".factory")).unwrap();
    fs::write(
        tmp.0.join(".factory/personas.toml"),
        "[slots.2]\nname = \"Mim Coppervein\"\n",
    )
    .unwrap();

    let runtime = Runtime::start(&tmp.0).await.unwrap();
    let mut slots: Vec<AgentSlot> = runtime.repo().list().await.unwrap();
    slots.sort_by_key(|s| s.slot_index);
    assert_eq!(slots.len(), DEFAULT_ROLES.len());
    assert_eq!(slots[2].id, "slot-2");
    assert_eq!(slots[2].dwarf_name, "Mim Coppervein");
    assert_eq!(slots[0].status, SlotStatus::Working);
    assert_eq!(slots[1].status, SlotStatus::IdlePub);

    runtime
        .repo()
        .update::<AgentSlot>("slot-1", |s| s.status = SlotStatus::TerminatedQuarters)
        .await
        .unwrap();
    runtime.shutdown().await;

    let runtime = Runtime::start(&tmp.0).await.unwrap();
    let again: Vec<AgentSlot> = runtime.repo().list().await.unwrap();
    assert_eq!(again.len(), DEFAULT_ROLES.len());
    let first: AgentSlot = runtime.repo().get("slot-1").await.unwrap().unwrap();
    assert_eq!(first.status, SlotStatus::TerminatedQuarters);
    runtime.shutdown().await;
}

#[tokio::test]
async fn an_unreadable_persona_file_is_reported_and_the_defaults_are_used() {
    let tmp = TempDir::new();
    fs::create_dir_all(tmp.0.join(".factory")).unwrap();
    fs::write(tmp.0.join(".factory/personas.toml"), "not = [toml").unwrap();

    let mut runtime = Runtime::start(&tmp.0).await.unwrap();
    let notices = runtime.take_notices();
    assert!(
        notices.iter().any(|n| n.contains("personas.toml")),
        "{notices:?}"
    );
    let slots: Vec<AgentSlot> = runtime.repo().list().await.unwrap();
    assert_eq!(slots.len(), DEFAULT_ROLES.len());
    runtime.shutdown().await;
}

#[tokio::test]
async fn the_gate_warden_is_summoned_to_deliver_a_finished_sprint() {
    let tmp = TempDir::new();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &tmp.0));
    let orchestrator = Orchestrator::new(repo.clone(), sync);
    repo.put(FactoryState {
        status: FactoryStatus::ExecutingSprint,
        current_sprint: Some("s-001".into()),
        ..FactoryState::default()
    })
    .await
    .unwrap();
    repo.put(TaskRecord {
        id: "p-001/t-001".into(),
        spec: Some("p-001".into()),
        sprint: Some("s-001".into()),
        code: "t-001".into(),
        title: "T".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status: TaskStatus::PrOpen,
        objectives_done: 1,
        objectives_total: 1,
        progress_pct: 100.0,
        worktree_path: None,
        branch_name: None,
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    })
    .await
    .unwrap();
    let persona = assign_persona(6, "integrator / qa", &none());
    repo.put(persona.new_slot(6)).await.unwrap();

    let sent = orchestrator.hand_off_delivery("s-001").await.unwrap();

    assert_eq!(sent.len(), 2, "{sent:?}");
}
