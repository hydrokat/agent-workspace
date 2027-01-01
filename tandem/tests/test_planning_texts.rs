//! Texts opened and saved by the reading window, on the real database.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use tandem::foundry::store::SurrealKvDb;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::planning_view::data::{PlanningItem, comment_stored, load_stored};
use tandem::planning_view::delete::delete_item;
use tandem::planning_view::texts::{
    SaveOutcome, TextTarget, comment_text, open_document, open_file, open_stored, open_text,
    save_document, save_file, save_item, save_text,
};
use tandem::ui::reader::Editable;

const TASK: &str = "specs/p-001-app/t-001.md";
const BODY: &str = "# t-001: Do it\n\n## Status\n- [ ] Pending\n";
const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("texts_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(path.join("ws/specs/p-001-app")).unwrap();
        std::fs::create_dir_all(path.join("db")).unwrap();
        Self(path)
    }

    fn workspace(&self) -> PathBuf {
        self.0.join("ws")
    }

    fn store_mode(&self) {
        let factory = self.workspace().join(".factory");
        std::fs::create_dir_all(&factory).unwrap();
        std::fs::write(factory.join("workspace.json"), r#"{"authority":"store"}"#).unwrap();
    }

    async fn repo(&self) -> Repo<SurrealKvDb> {
        Repo::new(Arc::new(
            SurrealKvDb::open(&self.0.join("db")).await.unwrap(),
        ))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "agent-1".into(),
    }
}

async fn put_doc(repo: &Repo<SurrealKvDb>, id: &str, body: &str) {
    let op = DocWriteOp {
        id: id.into(),
        kind: DocumentKind::SpecTask,
        media_type: DocumentMediaType::Markdown,
        body: body.into(),
        meta: json!({ "kept": true }),
        expected: ExpectedRevision::Any,
    };
    DocumentStore::new(repo.clone())
        .put(op, agent())
        .await
        .unwrap();
}

async fn put_task(repo: &Repo<SurrealKvDb>, file_path: Option<&str>) -> TextTarget {
    let task: TaskRecord = serde_json::from_value(json!({
        "id": "task-1", "spec": null, "sprint": null, "code": "t-001", "title": "Do it",
        "file_path": file_path, "content_hash": null, "owned_paths": [], "depends_on": [],
        "verify_cmd": null, "status": "QUEUED", "objectives_done": 0, "objectives_total": 0,
        "progress_pct": 0.0, "worktree_path": null, "branch_name": null, "retry_count": 0,
        "review_rounds": 0
    }))
    .unwrap();
    repo.put(TaskRecord {
        id: "task-1".into(),
        ..task
    })
    .await
    .unwrap();
    TextTarget::Task("task-1".into())
}

fn saved(outcome: SaveOutcome) -> tandem::ui::reader::ReaderDoc {
    match outcome {
        SaveOutcome::Saved(doc) => doc,
        SaveOutcome::Conflict(doc) => panic!("conflict with {doc:?}"),
    }
}

fn conflict(outcome: SaveOutcome) -> tandem::ui::reader::ReaderDoc {
    match outcome {
        SaveOutcome::Conflict(doc) => doc,
        SaveOutcome::Saved(doc) => panic!("saved {doc:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_text_is_saved_only_over_the_revision_that_was_opened() {
    let dir = TempDir::new();
    dir.store_mode();
    let (ws, repo) = (dir.workspace(), dir.repo().await);
    put_doc(&repo, TASK, BODY).await;
    let target = put_task(&repo, Some(TASK)).await;

    let opened = open_text(&ws, &repo, &target).await.unwrap();
    assert_eq!(opened.heading, "TASK p-001-app/t-001 · Pending · rev 1");
    assert_eq!(opened.editable, Editable::Body);
    assert_eq!(opened.save_warning, None);

    let edited = format!("{BODY}mine\n");
    let after = saved(
        save_text(&ws, &repo, &target, "", &edited, &opened.version)
            .await
            .unwrap(),
    );
    assert_eq!(
        (after.body.as_str(), after.version.as_str()),
        (&*edited, "2")
    );

    let stale = conflict(
        save_text(&ws, &repo, &target, "", "stale", &opened.version)
            .await
            .unwrap(),
    );
    assert_eq!((stale.body, stale.version), (edited.clone(), "2".into()));

    let store = DocumentStore::new(repo.clone());
    let current = store.get(TASK).await.unwrap().unwrap();
    assert_eq!(current.body, edited);
    assert_eq!(current.meta, json!({ "kept": true }));
    assert_eq!(current.updated_by.kind, ActorKind::User);
    let history: Vec<DocumentRevisionRecord> = repo.list().await.unwrap();
    let mut bodies: Vec<_> = history
        .iter()
        .map(|r| (r.revision, r.body.as_str()))
        .collect();
    bodies.sort();
    assert_eq!(bodies, [(1, BODY), (2, edited.as_str())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_joins_the_newest_stored_text() {
    let dir = TempDir::new();
    dir.store_mode();
    let (ws, repo) = (dir.workspace(), dir.repo().await);
    put_doc(&repo, TASK, BODY).await;
    let target = put_task(&repo, Some(TASK)).await;
    put_doc(&repo, TASK, &format!("{BODY}newer\n")).await;
    comment_text(&ws, &repo, &target, "look\nhere")
        .await
        .unwrap();
    let doc = open_text(&ws, &repo, &target).await.unwrap();
    assert!(doc.body.contains("newer"));
    assert!(doc.body.contains("(user, open): look here"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_with_a_secret_is_masked_and_read_only() {
    let dir = TempDir::new();
    dir.store_mode();
    let (ws, repo) = (dir.workspace(), dir.repo().await);
    put_doc(&repo, TASK, &format!("token {TOKEN}\n")).await;
    let target = put_task(&repo, Some(TASK)).await;
    let doc = open_text(&ws, &repo, &target).await.unwrap();
    assert!(!doc.body.contains(TOKEN));
    assert!(matches!(doc.editable, Editable::No(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviewed_spec_warns_before_a_save() {
    let dir = TempDir::new();
    dir.store_mode();
    let (ws, repo) = (dir.workspace(), dir.repo().await);
    put_doc(&repo, TASK, BODY).await;
    let target = put_task(&repo, Some(TASK)).await;
    repo.audit(agent(), "plan.ready", "p-001-other", json!({}))
        .await
        .unwrap();
    let doc = open_text(&ws, &repo, &target).await.unwrap();
    assert_eq!(doc.save_warning, None);
    repo.audit(agent(), "plan.ready", "p-001-app", json!({}))
        .await
        .unwrap();
    let doc = open_text(&ws, &repo, &target).await.unwrap();
    assert!(doc.save_warning.unwrap().contains("reviewed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_without_a_document_has_only_its_title() {
    let dir = TempDir::new();
    let (ws, repo) = (dir.workspace(), dir.repo().await);
    let target = put_task(&repo, None).await;
    let doc = open_text(&ws, &repo, &target).await.unwrap();
    assert_eq!(
        (doc.title.as_str(), &doc.editable),
        ("Do it", &Editable::Title)
    );
    assert!(doc.no_comments.is_some());
    assert!(comment_text(&ws, &repo, &target, "x").await.is_err());

    assert!(
        save_text(&ws, &repo, &target, " ", "", &doc.version)
            .await
            .is_err()
    );
    let after = saved(
        save_text(&ws, &repo, &target, "Better", "", &doc.version)
            .await
            .unwrap(),
    );
    assert_eq!(after.title, "Better");
    conflict(
        save_text(&ws, &repo, &target, "Stale", "", &doc.version)
            .await
            .unwrap(),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idea_is_edited_unless_it_changed() {
    let dir = TempDir::new();
    let (ws, repo) = (dir.workspace(), dir.repo().await);
    let idea: IdeaRecord = serde_json::from_value(json!({
        "title": "Idea", "text": "text\n", "status": "INBOX", "feasibility_path": null,
        "verdict": null, "options": [], "chosen_option": null, "spec": null,
        "comments": [{ "id": "c", "author": { "kind": "user", "id": "ana" }, "text": "hm", "created_at": 1.0 }],
        "actor": { "kind": "user", "id": "ana" }, "created_at": 1.0
    }))
    .unwrap();
    repo.put(IdeaRecord {
        id: "idea-1".into(),
        ..idea
    })
    .await
    .unwrap();
    let target = TextTarget::Idea("idea-1".into());
    let doc = open_text(&ws, &repo, &target).await.unwrap();
    assert_eq!(doc.comments, ["ana: hm"]);
    assert_eq!(doc.editable, Editable::TitleAndBody);

    let after = saved(
        save_text(&ws, &repo, &target, "New", "text\nmore\n", &doc.version)
            .await
            .unwrap(),
    );
    assert_eq!(
        (after.title.as_str(), after.body.as_str()),
        ("New", "text\nmore\n")
    );
    assert_eq!(after.comments, ["ana: hm"]);
    let now = conflict(
        save_text(&ws, &repo, &target, "Old", "x", &doc.version)
            .await
            .unwrap(),
    );
    assert_eq!(now.title, "New");
    assert!(
        save_text(&ws, &repo, &target, "", "x", &now.version)
            .await
            .is_err()
    );
}

fn write(ws: &Path, text: &str) {
    std::fs::write(ws.join(TASK), text).unwrap();
}

#[test]
fn a_workspace_file_is_saved_only_over_the_text_that_was_opened() {
    let dir = TempDir::new();
    let ws = dir.workspace();
    write(&ws, "one\r\ntwo\r\n");
    let doc = open_document(&ws, TASK).unwrap();
    assert_eq!(doc.body, "one\ntwo\n");
    saved(save_document(&ws, TASK, "", "one\ntwo\nthree\n", &doc.version).unwrap());
    let bytes = std::fs::read_to_string(ws.join(TASK)).unwrap();
    assert_eq!(bytes, "one\r\ntwo\r\nthree\r\n");
    let newer = conflict(save_document(&ws, TASK, "", "lost?", &doc.version).unwrap());
    assert_eq!(newer.body, "one\ntwo\nthree\n");
    assert_eq!(std::fs::read_to_string(ws.join(TASK)).unwrap(), bytes);
}

#[test]
fn control_characters_make_a_text_read_only() {
    let dir = TempDir::new();
    write(&dir.workspace(), "a\x1b[31mb");
    let doc = open_file(&dir.workspace(), TASK).unwrap();
    assert_eq!(doc.body, "ab");
    assert!(matches!(doc.editable, Editable::No(_)));
}

#[test]
fn paths_outside_the_plans_and_links_are_refused() {
    let dir = TempDir::new();
    let ws = dir.workspace();
    let secret = dir.0.join("secret.md");
    std::fs::write(&secret, "keep").unwrap();
    std::os::unix::fs::symlink(&secret, ws.join("specs/p-001-app/t-002.md")).unwrap();
    std::os::unix::fs::symlink(&dir.0, ws.join("specs/p-002-app")).unwrap();
    for id in [
        "../secret.md",
        "specs/../../secret.md",
        "/etc/hosts",
        ".factory/workspace.json",
        "specs/p-001-app/t-002.md",
        "specs/p-002-app/secret.md",
        "specs/p-001-app/none.md",
    ] {
        assert!(open_file(&ws, id).is_err(), "{id} was opened");
        assert!(save_file(&ws, id, "x", "v").is_err(), "{id} was saved");
    }
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "keep");
}

const REPORT: &str = "specs/feasibility/dark.md";
const VERDICT: &str = "# Feasibility: Dark\n<!-- feasibility: {\"verdict\": \"feasible\", \"effort\": \"S\"} -->\n\nBody\n";

async fn put_report(repo: &Repo<SurrealKvDb>, id: &str, body: &str) {
    DocumentStore::new(repo.clone())
        .put(
            DocWriteOp {
                id: id.into(),
                kind: DocumentKind::Other,
                media_type: DocumentMediaType::Markdown,
                body: body.into(),
                meta: json!({ "kept": true }),
                expected: ExpectedRevision::Any,
            },
            agent(),
        )
        .await
        .unwrap();
}

async fn put_idea(repo: &Repo<SurrealKvDb>, text: &str) {
    let idea: IdeaRecord = serde_json::from_value(json!({
        "title": "Idea", "text": text, "status": "INBOX", "feasibility_path": null,
        "verdict": null, "options": [], "chosen_option": null, "spec": null,
        "actor": { "kind": "user", "id": "ana" }, "created_at": 1.0
    }))
    .unwrap();
    repo.put(IdeaRecord {
        id: "idea-1".into(),
        ..idea
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_window_opens_comments_on_and_edits_an_idea() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_idea(&repo, "text\n").await;

    let opened = open_stored(&repo, "ideas/idea-1").await.unwrap();
    assert_eq!(opened.title, "Idea");
    comment_stored(&repo, "ideas/idea-1", "keep it small", "now")
        .await
        .unwrap();
    assert!(
        comment_stored(&repo, "ideas/idea-1", &"x".repeat(2001), "now")
            .await
            .is_err()
    );

    let after = saved(
        save_item(&repo, "ideas/idea-1", "New", "more\n", &opened.version)
            .await
            .unwrap(),
    );
    assert_eq!(
        (after.title.as_str(), after.body.as_str()),
        ("New", "more\n")
    );
    assert_eq!(after.comments.len(), 1);
    assert!(after.comments[0].ends_with(": keep it small"));
    let stale = conflict(
        save_item(&repo, "ideas/idea-1", "Old", "x", &opened.version)
            .await
            .unwrap(),
    );
    assert_eq!(stale.title, "New");

    let audits: Vec<AuditRecord> = repo.list().await.unwrap();
    for action in ["foundry.idea.comment", "foundry.idea.update"] {
        let audit = audits.iter().find(|a| a.action == action).unwrap();
        assert_eq!(audit.actor.kind, ActorKind::User, "{action}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_is_commented_on_and_edited_without_losing_its_verdict() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_report(&repo, REPORT, VERDICT).await;

    let opened = open_stored(&repo, REPORT).await.unwrap();
    assert_eq!(opened.heading, "FEASIBILITY dark · rev 1");
    comment_stored(&repo, REPORT, "check mobile", "now")
        .await
        .unwrap();
    let commented = open_stored(&repo, REPORT).await.unwrap();
    assert!(commented.body.contains("(user, open): check mobile"));

    conflict(
        save_item(&repo, REPORT, "", "stale", &opened.version)
            .await
            .unwrap(),
    );
    for broken in [
        "# Feasibility: Dark\n",
        "<!-- feasibility: {\"verdict\": \"maybe\", \"effort\": \"S\"} -->\n",
    ] {
        let reason = save_item(&repo, REPORT, "", broken, &commented.version)
            .await
            .unwrap_err();
        assert!(reason.contains("verdict line"), "{reason}");
    }
    let edited = format!("{}more\n", commented.body);
    saved(
        save_item(&repo, REPORT, "", &edited, &commented.version)
            .await
            .unwrap(),
    );
    let record = DocumentStore::new(repo.clone())
        .get(REPORT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.kind, DocumentKind::Other);
    assert_eq!(record.meta, json!({ "kept": true }));
}

#[tokio::test(flavor = "multi_thread")]
async fn hidden_parts_are_read_only_and_other_paths_are_refused() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_idea(&repo, "escape \u{1b}[31m").await;
    let idea = open_stored(&repo, "ideas/idea-1").await.unwrap();
    assert!(matches!(idea.editable, Editable::No(_)));

    put_report(&repo, REPORT, &format!("token {TOKEN}\n")).await;
    let report = open_stored(&repo, REPORT).await.unwrap();
    assert!(!report.body.contains(TOKEN));
    assert!(matches!(report.editable, Editable::No(_)));

    assert!(
        open_stored(&repo, "specs/feasibility/../../secret.md")
            .await
            .is_err()
    );
    assert!(open_stored(&repo, "ideas/idea-404").await.is_err());
}

async fn listed(repo: &Repo<SurrealKvDb>) -> (Option<PlanningItem>, Option<PlanningItem>) {
    let snap = load_stored(repo).await.unwrap();
    (
        snap.ideas.first().cloned(),
        snap.feasibility.first().cloned(),
    )
}

async fn link(repo: &Repo<SurrealKvDb>, change: impl FnOnce(&mut IdeaRecord) + Send) {
    repo.update::<IdeaRecord>("idea-1", change).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_idea_leaves_its_report_and_is_audited_as_the_user() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_idea(&repo, "text").await;
    put_report(&repo, REPORT, VERDICT).await;
    link(&repo, |i| i.feasibility_path = Some(REPORT.into())).await;

    let (idea, _) = listed(&repo).await;
    delete_item(&repo, &idea.unwrap()).await.unwrap();

    let (idea, report) = listed(&repo).await;
    assert!(idea.is_none() && report.is_some());
    let audits: Vec<AuditRecord> = repo.list().await.unwrap();
    let audit = audits
        .iter()
        .find(|a| a.action == "foundry.idea.delete")
        .unwrap();
    assert_eq!(audit.actor.kind, ActorKind::User);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_report_clears_the_link_and_verdict_of_its_idea() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_idea(&repo, "text").await;
    put_report(&repo, REPORT, VERDICT).await;
    link(&repo, |i| {
        i.feasibility_path = Some(REPORT.into());
        i.verdict = Some("feasible".into());
    })
    .await;

    let (_, report) = listed(&repo).await;
    delete_item(&repo, &report.unwrap()).await.unwrap();

    let idea: IdeaRecord = repo.get("idea-1").await.unwrap().unwrap();
    assert_eq!((idea.feasibility_path, idea.verdict), (None, None));
    let store = DocumentStore::new(repo.clone());
    assert!(store.get(REPORT).await.unwrap().is_none());
    assert!(
        store
            .get_including_deleted(REPORT)
            .await
            .unwrap()
            .unwrap()
            .deleted
    );
    let audits: Vec<AuditRecord> = repo.list().await.unwrap();
    let audit = audits
        .iter()
        .find(|a| a.action == "feasibility.delete")
        .unwrap();
    assert_eq!(audit.actor.kind, ActorKind::User);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_is_refused_for_planned_changed_or_foreign_items() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_idea(&repo, "text").await;
    put_report(&repo, REPORT, VERDICT).await;
    put_doc(&repo, TASK, BODY).await;

    let (idea, report) = listed(&repo).await;
    let (idea, report) = (idea.unwrap(), report.unwrap());
    comment_stored(&repo, "ideas/idea-1", "new", "now")
        .await
        .unwrap();
    comment_stored(&repo, REPORT, "new", "now").await.unwrap();
    for stale in [&idea, &report] {
        let reason = delete_item(&repo, stale).await.unwrap_err();
        assert!(reason.contains("changed"), "{reason}");
    }

    let plans: [fn(&mut IdeaRecord); 3] = [
        |i| i.spec = Some("p-001-app".into()),
        |i| i.sprint = Some("s-001".into()),
        |i| i.task_ids = vec!["t-001".into()],
    ];
    for plan in plans {
        link(&repo, |i| {
            (i.spec, i.sprint, i.task_ids) = (None, None, Vec::new());
            plan(i);
        })
        .await;
        let (idea, _) = listed(&repo).await;
        let reason = delete_item(&repo, &idea.unwrap()).await.unwrap_err();
        assert!(reason.contains("is kept"), "{reason}");
    }

    let mut foreign = report.clone();
    foreign.doc_id = TASK.into();
    assert!(delete_item(&repo, &foreign).await.is_err());
    assert!(
        DocumentStore::new(repo.clone())
            .get(TASK)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_in_a_report_heading_is_not_listed() {
    let dir = TempDir::new();
    let repo = dir.repo().await;
    put_report(&repo, REPORT, &format!("# Use {TOKEN}\n")).await;
    let (_, report) = listed(&repo).await;
    let report = report.unwrap();
    assert!(!report.title.contains(TOKEN), "{}", report.title);
    delete_item(&repo, &report).await.unwrap();
}
