use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tandem::factory::ids::new_idea_id;
use tandem::factory::machine::Command;
use tandem::factory::model::{Actor as LegacyActor, ActorKind as LegacyKind, FactorySettings};
use tandem::factory::store::FactoryStore;
use tandem::foundry::orchestrator::delivery::ConfirmedChecksFile;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::migrate::{
    MAX_LEGACY_LOG_BYTES, MIGRATION_MARKER_ID, import_legacy_factory, import_once,
};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;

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
    for table in tandem::foundry::store::Table::ALL {
        let rows = tandem::foundry::store::FoundryDb::list(repo.db().as_ref(), table)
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

fn settings_with_checks(ws: &Workspace, checks: serde_json::Value) {
    let mut settings = serde_json::to_value(FactorySettings::default()).unwrap();
    settings["max_parallel_agents"] = 3.into();
    settings["checks"] = checks;
    fs::write(ws.factory().join("settings.json"), settings.to_string()).unwrap();
}

fn proposal(ws: &Workspace) -> PathBuf {
    ws.0.join("checks.toml")
}

async fn first_start(ws: &Workspace, repo: &Repo<FakeFoundryDb>) -> String {
    import_once(&ws.0, &proposal(ws), repo).await.join("\n")
}

async fn imported(repo: &Repo<FakeFoundryDb>) -> bool {
    repo.factory_state().await.unwrap().legacy_imported
}

#[tokio::test]
async fn the_first_start_imports_once_and_says_what() {
    let ws = Workspace::new();
    ws.create_idea("one");
    ws.question("q-aaaa", "open");
    settings_with_checks(&ws, serde_json::json!({}));
    let before = snapshot(&ws.0);
    let repo = repo();

    let notice = first_start(&ws, &repo).await;
    assert!(
        notice.contains("1 idea, 0 runs, 1 open question"),
        "{notice}"
    );
    assert!(
        notice.contains("Approvals") && notice.contains("not imported"),
        "{notice}"
    );
    assert!(imported(&repo).await);
    assert_eq!(repo.factory_state().await.unwrap().max_workers, 3);
    assert_eq!(snapshot(&ws.0), before);
    assert!(!proposal(&ws).exists());

    ws.create_idea("two");
    assert_eq!(first_start(&ws, &repo).await, "");
    let specs = repo.list::<SpecRecord>().await.unwrap();
    assert_eq!(specs.len(), 1, "{specs:?}");
}

#[tokio::test]
async fn nothing_to_import_says_nothing_and_stays_open() {
    let ws = Workspace::new();
    let repo = repo();
    assert_eq!(first_start(&ws, &repo).await, "");
    assert!(!imported(&repo).await);

    ws.create_idea("later");
    assert!(first_start(&ws, &repo).await.contains("1 idea"));
}

#[tokio::test]
async fn confirmed_checks_become_an_unconfirmed_proposal() {
    let ws = Workspace::new();
    ws.create_idea("one");
    let confirmed = |argv: &[&str]| {
        serde_json::json!({
            "test": [argv], "lint": [], "timeout_secs": 7200,
            "confirmed_by": "alice", "confirmed_at": 1.0
        })
    };
    settings_with_checks(
        &ws,
        serde_json::json!({
            "app": confirmed(&["cargo", "test"]),
            "web": confirmed(&["npm", "test"]),
            "draft": {"test": [["never-copied"]]},
            "odd\nconfirmed_by = \"x\"": confirmed(&["sneaky"]),
            "multi": confirmed(&["a\nconfirmed_by = \"x\""]),
        }),
    );

    let notice = first_start(&ws, &repo()).await;
    assert!(notice.contains("unconfirmed"), "{notice}");
    let text = fs::read_to_string(proposal(&ws)).unwrap();
    let file: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(file["test"][0][0].as_str(), Some("cargo"), "{text}");
    assert_eq!(file["timeout_secs"].as_integer(), Some(3600));
    assert!(file.get("confirmed_by").is_none(), "{text}");
    assert!(text.contains("# test = [[\"npm\", \"test\"]]"), "{text}");
    for absent in ["never-copied", "sneaky", "alice"] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }
    let refused = ConfirmedChecksFile::new(&ws.0).load().unwrap_err();
    assert!(refused.contains("not confirmed"), "{refused}");

    let again = Workspace::new();
    again.create_idea("one");
    settings_with_checks(&again, serde_json::json!({"app": confirmed(&["true"])}));
    fs::write(proposal(&again), "mine").unwrap();
    let notice = first_start(&again, &repo()).await;
    assert!(notice.contains("already exists"), "{notice}");
    assert_eq!(fs::read_to_string(proposal(&again)).unwrap(), "mine");
}

#[tokio::test]
async fn a_refused_import_is_a_notice_and_runs_again_next_time() {
    let oversized = Workspace::new();
    oversized.create_idea("one");
    let log = fs::OpenOptions::new()
        .write(true)
        .open(oversized.factory().join("events.jsonl"))
        .unwrap();
    log.set_len(MAX_LEGACY_LOG_BYTES + 1).unwrap();

    #[cfg(unix)]
    let linked = {
        let ws = Workspace::new();
        ws.create_idea("one");
        let path = ws.factory().join("events.jsonl");
        fs::rename(&path, ws.0.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(ws.0.join("elsewhere"), &path).unwrap();
        ws
    };

    for ws in [
        &oversized,
        #[cfg(unix)]
        &linked,
    ] {
        let repo = repo();
        let notice = first_start(ws, &repo).await;
        assert!(notice.contains("was not imported"), "{notice}");
        assert!(repo.list::<SpecRecord>().await.unwrap().is_empty());
        assert!(!imported(&repo).await);
    }
}

#[tokio::test]
async fn ids_that_are_not_well_formed_are_not_imported() {
    let ws = Workspace::new();
    let id = ws.create_idea("one");
    let path = ws.factory().join("events.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(&id, "../x")).unwrap();
    ws.question("q-aaaa", "open");
    let queries = ws.0.join(".agent-workspace/coordination/queries");
    let question = fs::read_to_string(queries.join("q-aaaa.md")).unwrap();
    fs::write(
        queries.join("q-aaaa.md"),
        question.replace("q-aaaa", "../y"),
    )
    .unwrap();

    let repo = repo();
    let notice = first_start(&ws, &repo).await;
    assert!(notice.contains("was not imported"), "{notice}");
    assert_nothing_imported_but_state(&repo).await;
}

async fn assert_nothing_imported_but_state(repo: &Repo<FakeFoundryDb>) {
    assert!(repo.list::<SpecRecord>().await.unwrap().is_empty());
    assert!(repo.list::<QuestionRecord>().await.unwrap().is_empty());
}
