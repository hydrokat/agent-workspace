use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tandem::factory::foundry_db::FakeFoundryDb;
use tandem::factory::foundry_db::migrate::{MIGRATION_MARKER_ID, import_legacy_factory};
use tandem::factory::foundry_db::models::*;
use tandem::factory::foundry_db::repo::Repo;
use tandem::factory::ids::new_idea_id;
use tandem::factory::machine::Command;
use tandem::factory::model::{Actor as LegacyActor, ActorKind as LegacyKind};
use tandem::factory::store::FactoryStore;

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("foundry-mig-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn factory(&self) -> PathBuf {
        self.0.join(".agent-workspace").join("factory")
    }

    fn create_idea(&self, title: &str) -> String {
        let id = new_idea_id();
        let command = Command::Create {
            id: id.clone(),
            title: title.into(),
            text: "text".into(),
            owner: "alice".into(),
        };
        let actor = LegacyActor {
            kind: LegacyKind::User,
            id: "alice".into(),
        };
        FactoryStore::new(&self.0)
            .execute(&id, command, &actor)
            .unwrap();
        id
    }

    fn question(&self, id: &str, status: &str) {
        let dir = self.0.join(".agent-workspace/coordination/queries");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{id}.md")),
            format!(
                "---\nid: \"{id}\"\nstatus: \"{status}\"\nasked_by: \"orchestrator-1\"\ntask: \"idea:x\"\nblocking_scope: \"\"\ncreated: 1.0\nquestion: \"Which one?\"\noptions: [\"a\", \"b\"]\nanswer: \"\"\nanswered_via: \"\"\n---\n"
            ),
        )
        .unwrap();
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() {
                pending.push(entry.path());
            } else {
                files.insert(entry.path(), fs::read(entry.path()).unwrap());
            }
        }
    }
    files
}

fn repo() -> Repo<FakeFoundryDb> {
    Repo::new(Arc::new(FakeFoundryDb::new()))
}

async fn assert_nothing_imported(repo: &Repo<FakeFoundryDb>) {
    for table in tandem::factory::foundry_db::Table::ALL {
        let rows = tandem::factory::foundry_db::FoundryDb::list(repo.db().as_ref(), table)
            .await
            .unwrap();
        assert!(rows.is_empty(), "{}: {rows:?}", table.name());
    }
}

#[tokio::test]
async fn imports_ideas_settings_and_open_questions_without_touching_the_source() {
    let ws = Workspace::new();
    let idea = ws.create_idea("First");
    fs::write(
        ws.factory().join("settings.json"),
        r#"{"max_parallel_agents": 2}"#,
    )
    .unwrap();
    ws.question("q-aaaa", "open");
    ws.question("q-bbbb", "answered");
    let before = snapshot(&ws.0.join(".agent-workspace"));
    let repo = repo();

    let report = import_legacy_factory(&ws.0, &repo).await.unwrap().unwrap();
    assert_eq!((report.ideas, report.runs, report.questions), (1, 0, 1));
    assert!(!report.already_imported);

    let spec: SpecRecord = repo.get(&idea).await.unwrap().unwrap();
    assert_eq!((spec.status.as_str(), spec.progress_pct), ("inbox", 0.0));
    assert!(spec.file_path.ends_with(&format!("ideas/{idea}.json")));
    assert_eq!(repo.factory_state().await.unwrap().max_workers, 2);
    let questions = repo.pending_questions().await.unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].prompt, "Which one?");
    assert_eq!(questions[0].actor.kind, ActorKind::Agent);
    assert_eq!(snapshot(&ws.0.join(".agent-workspace")), before);
}

#[tokio::test]
async fn migration_records_audit_marker() {
    let ws = Workspace::new();
    ws.create_idea("First");
    let repo = repo();
    import_legacy_factory(&ws.0, &repo).await.unwrap();

    let marker: AuditRecord = repo.get(MIGRATION_MARKER_ID).await.unwrap().unwrap();
    assert_eq!(marker.actor.kind, ActorKind::System);
    assert_eq!(marker.action, "import_legacy_factory");
    assert_eq!(marker.details["checksum"].as_str().unwrap().len(), 64);
    assert_eq!(marker.details["ideas"], 1);
}

#[tokio::test]
async fn rerunning_is_a_no_op_until_the_legacy_data_changes() {
    let ws = Workspace::new();
    ws.create_idea("First");
    ws.question("q-aaaa", "open");
    let repo = repo();
    import_legacy_factory(&ws.0, &repo).await.unwrap();

    let user = Actor {
        kind: ActorKind::User,
        id: "alice".into(),
    };
    let id = repo.pending_questions().await.unwrap()[0].id.clone();
    repo.answer_question(&id, "a", user).await.unwrap();
    let mut state = repo.factory_state().await.unwrap();
    state.max_workers = 7;
    repo.put(state).await.unwrap();

    let again = import_legacy_factory(&ws.0, &repo).await.unwrap().unwrap();
    assert!(again.already_imported);

    ws.create_idea("Second");
    let changed = import_legacy_factory(&ws.0, &repo).await.unwrap().unwrap();
    assert!(!changed.already_imported);
    assert_eq!(repo.list::<SpecRecord>().await.unwrap().len(), 2);
    assert!(repo.pending_questions().await.unwrap().is_empty());
    assert_eq!(repo.factory_state().await.unwrap().max_workers, 7);
}

#[tokio::test]
async fn workspace_without_a_legacy_store_is_left_alone() {
    let ws = Workspace::new();
    let repo = repo();
    assert!(import_legacy_factory(&ws.0, &repo).await.unwrap().is_none());
    assert_nothing_imported(&repo).await;
    assert!(!ws.0.join(".agent-workspace").exists());
}

#[tokio::test]
async fn corrupt_legacy_jsonl_line_fails_safely() {
    let ws = Workspace::new();
    ws.create_idea("First");
    let log = ws.factory().join("events.jsonl");
    let good = fs::read_to_string(&log).unwrap();

    fs::write(&log, format!("{good}{{\"v\":1,\"seq\":")).unwrap();
    let truncated = import_legacy_factory(&ws.0, &repo())
        .await
        .unwrap()
        .unwrap();
    assert!(truncated.truncated);
    assert_eq!(truncated.ideas, 1);

    fs::write(&log, format!("{good}not json\n")).unwrap();
    let repo = repo();
    assert!(import_legacy_factory(&ws.0, &repo).await.is_err());
    assert_nothing_imported(&repo).await;
}

#[tokio::test]
async fn unknown_actor_never_promoted_to_user() {
    let ws = Workspace::new();
    ws.create_idea("First");
    let log = ws.factory().join("events.jsonl");
    let good = fs::read_to_string(&log).unwrap();
    assert!(good.contains(r#""kind":"user""#));
    fs::write(&log, good.replace(r#""kind":"user""#, r#""kind":"root""#)).unwrap();
    let repo = repo();
    assert!(import_legacy_factory(&ws.0, &repo).await.is_err());
    assert_nothing_imported(&repo).await;
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_legacy_store_is_refused() {
    let ws = Workspace::new();
    let outside = Workspace::new();
    outside.create_idea("Elsewhere");
    std::os::unix::fs::symlink(
        outside.0.join(".agent-workspace"),
        ws.0.join(".agent-workspace"),
    )
    .unwrap();
    let repo = repo();
    assert!(import_legacy_factory(&ws.0, &repo).await.is_err());
    assert_nothing_imported(&repo).await;
}
