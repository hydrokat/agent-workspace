use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tandem::factory::redact::RedactContext;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::{Repo, sha256_hex};
use tandem::knowledge::search::search_kb;
use tandem::knowledge::sync::{SyncRecord, WaitingNote, load_record};
use tandem::mcp::tools::call_tool;

const GUIDE: &str = "knowledgebase/guidelines/security.md";
const STARTER: &str = "knowledgebase/context-history/key-decisions.md";

fn agent(id: &str) -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: id.to_string(),
    }
}

struct Fixture {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    store: DocumentStore<FakeFoundryDb>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("tdm-sync-{}", uuid::Uuid::new_v4().simple()));
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        let store = DocumentStore::new(repo.clone());
        let fixture = Self { root, repo, store };
        fixture.write(".factory/workspace.json", "{\"authority\":\"store\"}");
        fixture
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn exists(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.root.join(rel)).is_ok()
    }

    /// Writes a package note the way `update` does.
    fn deliver(&self, rel: &str, text: &str, managed: bool) {
        self.write(rel, text);
        let mut record = load_record(&self.root);
        let sha256 = sha256_hex(text.as_bytes());
        record
            .waiting
            .insert(rel.to_string(), WaitingNote { sha256, managed });
        self.save(&record);
    }

    fn save(&self, record: &SyncRecord) {
        self.write(
            ".factory/knowledge-sync.json",
            &serde_json::to_string(record).unwrap(),
        );
    }

    fn mark_synced(&self, rel: &str, text: &str) {
        let mut record = load_record(&self.root);
        record
            .synced
            .insert(rel.to_string(), sha256_hex(text.as_bytes()));
        self.save(&record);
    }

    async fn put(&self, id: &str, text: &str) -> u64 {
        let op = DocWriteOp {
            id: id.to_string(),
            kind: DocumentKind::KbNote,
            media_type: DocumentMediaType::Markdown,
            body: text.to_string(),
            meta: json!({ "title": "kept" }),
            expected: ExpectedRevision::Any,
        };
        self.store
            .put(op, agent("before"))
            .await
            .unwrap()
            .record
            .revision
    }

    async fn stored(&self, id: &str) -> Option<String> {
        self.store.get(id).await.unwrap().map(|doc| doc.body)
    }

    async fn call(&self, args: Value) -> Result<Value, String> {
        self.call_as("implementer:s-1", Some(&self.root), args)
            .await
    }

    async fn call_as(&self, id: &str, root: Option<&Path>, args: Value) -> Result<Value, String> {
        let redaction = RedactContext::default();
        call_tool("kb_sync", args, &self.repo, agent(id), &redaction, root)
            .await
            .map(|result| {
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
            })
            .map_err(|(_, message)| message)
    }

    async fn states(&self) -> BTreeMap<String, String> {
        let list = self.call(json!({ "mode": "list" })).await.unwrap();
        list["notes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["path"].as_str().unwrap().to_string(),
                    n["state"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    async fn note(&self, path: &str) -> Value {
        let list = self.call(json!({ "mode": "list" })).await.unwrap();
        let notes = list["notes"].as_array().unwrap();
        notes.iter().find(|n| n["path"] == path).unwrap().clone()
    }
}

fn choice(note: &Value, take: &str) -> Value {
    json!({
        "path": note["path"],
        "take": take,
        "file_hash": note["file_hash"],
        "stored_revision": note["stored_revision"],
    })
}

#[tokio::test]
async fn stores_new_and_changed_notes_and_deletes_the_folder() {
    let fx = Fixture::new();
    let new = "knowledgebase/guidelines/fresh-start.md";
    let own = "knowledgebase/team/how-we-work.md";
    let newest = "# Security\n\nNéw rule ✓ zebracorn\r\nno newline at the end";
    fx.put(GUIDE, "# Security\n\nold rule\n").await;
    fx.mark_synced(GUIDE, "# Security\n\nold rule\n");
    fx.deliver(GUIDE, newest, true);
    fx.deliver(new, "# Fresh start\n", true);
    fx.write(own, "# Ours\n");
    fx.put("knowledgebase/README.md", "# Index\n").await;
    fx.deliver("knowledgebase/README.md", "# Index\n", false);
    fx.write("knowledgebase/.DS_Store", "junk");
    fs::create_dir_all(fx.root.join("knowledgebase/db-schema/empty")).unwrap();

    let states = fx.states().await;
    assert_eq!(states[GUIDE], "changed");
    assert_eq!((&*states[new], &*states[own]), ("new", "new"));
    assert_eq!(states.len(), 3, "the unchanged note is only counted");
    assert!(
        fx.exists(GUIDE) && fx.stored(new).await.is_none(),
        "list changes nothing"
    );

    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(report["stored"].as_array().unwrap().len(), 3, "{report}");
    assert_eq!(report["already_same"], 1);
    assert_eq!(report["folder_deleted"], true);
    assert!(!fx.exists("knowledgebase"));
    assert_eq!(fx.stored(GUIDE).await.as_deref(), Some(newest));
    assert_eq!(fx.stored(own).await.as_deref(), Some("# Ours\n"));

    let doc = fx.store.get(GUIDE).await.unwrap().unwrap();
    assert_eq!(
        (doc.revision, doc.updated_by.id.as_str()),
        (2, "implementer:s-1")
    );
    assert_eq!(doc.meta["title"], "kept");
    let hits = search_kb(fx.repo.db().as_ref(), "zebracorn", vec![], None, 5)
        .await
        .unwrap();
    assert_eq!(hits[0].document, GUIDE);

    let record = load_record(&fx.root);
    assert!(record.waiting.is_empty());
    assert_eq!(record.synced[GUIDE], sha256_hex(newest.as_bytes()));
    assert!(
        !record.synced.contains_key(own),
        "only package notes are recorded"
    );
}

#[tokio::test]
async fn a_starter_never_replaces_a_stored_note() {
    let fx = Fixture::new();
    fx.put(STARTER, "# Key decisions\n\n80 KB of history\n")
        .await;
    fx.deliver(STARTER, "# Key decisions\n", false);
    assert_eq!(fx.states().await[STARTER], "kept");

    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(report["kept_stored"][0], STARTER);
    assert!(fx.stored(STARTER).await.unwrap().contains("80 KB"));
    assert!(!fx.exists("knowledgebase"));
    assert!(load_record(&fx.root).synced.contains_key(STARTER));
}

#[tokio::test]
async fn an_edited_note_waits_for_the_users_choice() {
    for (take, expected) in [("file", "package\n"), ("stored", "ours\n")] {
        let fx = Fixture::new();
        fx.put(GUIDE, "ours\n").await;
        fx.mark_synced(GUIDE, "first\n");
        fx.deliver(GUIDE, "package\n", true);

        let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
        assert_eq!(report["needs_choice"][0]["state"], "edited");
        assert_eq!(report["folder_deleted"], false);
        assert!(fx.exists(GUIDE));
        assert_eq!(fx.stored(GUIDE).await.as_deref(), Some("ours\n"));

        let choices = json!([choice(&report["needs_choice"][0], take)]);
        let report = fx
            .call(json!({ "mode": "apply", "choices": choices }))
            .await
            .unwrap();
        assert_eq!(report["folder_deleted"], true, "{report}");
        assert_eq!(fx.stored(GUIDE).await.as_deref(), Some(expected));
        let history = fx.store.history(GUIDE).await.unwrap();
        assert!(
            history.iter().any(|r| r.body == "ours\n"),
            "the old text can be found again"
        );
    }
}

#[tokio::test]
async fn without_a_record_or_after_a_deletion_the_user_is_asked() {
    let fx = Fixture::new();
    fx.put(GUIDE, "stored\n").await;
    fx.deliver(GUIDE, "package\n", true);
    assert_eq!(
        fx.states().await[GUIDE],
        "edited",
        "nobody knows who wrote the stored text"
    );

    fx.store
        .delete(GUIDE, ExpectedRevision::Any, agent("user"))
        .await
        .unwrap();
    assert_eq!(fx.states().await[GUIDE], "deleted");
    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(report["needs_choice"][0]["path"], GUIDE);
    assert!(
        fx.stored(GUIDE).await.is_none(),
        "a deleted note does not come back by itself"
    );

    let choices = json!([choice(&fx.note(GUIDE).await, "file")]);
    fx.call(json!({ "mode": "apply", "choices": choices }))
        .await
        .unwrap();
    assert_eq!(fx.stored(GUIDE).await.as_deref(), Some("package\n"));
}

#[tokio::test]
async fn a_choice_counts_only_for_what_the_user_saw() {
    let fx = Fixture::new();
    fx.put(GUIDE, "ours\n").await;
    fx.write(GUIDE, "file one\n");
    let seen = fx.note(GUIDE).await;

    fx.write(GUIDE, "file two\n");
    let args = json!({ "mode": "apply", "choices": [choice(&seen, "file")] });
    fx.call(args.clone()).await.unwrap();
    assert_eq!(
        fx.stored(GUIDE).await.as_deref(),
        Some("ours\n"),
        "the file changed"
    );

    fx.write(GUIDE, "file one\n");
    fx.put(GUIDE, "ours, newer\n").await;
    fx.call(args).await.unwrap();
    assert_eq!(
        fx.stored(GUIDE).await.as_deref(),
        Some("ours, newer\n"),
        "the note changed"
    );
    assert!(fx.exists(GUIDE));
}

#[cfg(unix)]
#[tokio::test]
async fn what_cannot_be_stored_stays_and_is_named() {
    let fx = Fixture::new();
    let outside = Fixture::new();
    outside.write("secret.md", "outside\n");
    outside.write("dir/note.md", "outside\n");
    fx.write("knowledgebase/a.md", "a\n");
    fx.write("knowledgebase/old.md.bak", "backup\n");
    fx.write("knowledgebase/picture.png", "png");
    std::os::unix::fs::symlink(
        outside.root.join("secret.md"),
        fx.root.join("knowledgebase/l.md"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.root.join("dir"),
        fx.root.join("knowledgebase/linked"),
    )
    .unwrap();

    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(report["stored"], json!(["knowledgebase/a.md"]));
    assert_eq!(report["folder_deleted"], false);
    let named: Vec<&str> = report["cannot_store"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap())
        .collect();
    for rel in ["l.md", "linked", "picture.png", "old.md.bak"] {
        let rel = format!("knowledgebase/{rel}");
        assert!(
            named.contains(&rel.as_str()) && fx.exists(&rel),
            "{rel}: {named:?}"
        );
    }
    assert!(fx.stored("knowledgebase/l.md").await.is_none());
    assert!(outside.exists("secret.md") && outside.exists("dir/note.md"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_folder_is_left_alone() {
    let fx = Fixture::new();
    let outside = Fixture::new();
    outside.write("kb/note.md", "outside\n");
    std::os::unix::fs::symlink(outside.root.join("kb"), fx.root.join("knowledgebase")).unwrap();
    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(report["folder_deleted"], false);
    assert_eq!(report["cannot_store"][0]["path"], "knowledgebase");
    assert!(outside.exists("kb/note.md") && fx.exists("knowledgebase"));
}

#[tokio::test]
async fn refuses_workspaces_with_files_workers_and_unknown_arguments() {
    let fx = Fixture::new();
    fx.write("knowledgebase/a.md", "a\n");
    let apply = json!({ "mode": "apply" });
    for id in ["worker", "worker:slot-1"] {
        let refused = fx.call_as(id, Some(&fx.root), apply.clone()).await;
        assert!(refused.unwrap_err().contains("Foundry workers"));
    }
    assert!(fx.call_as("mcp", None, apply.clone()).await.is_err());
    assert!(fx.call(json!({ "mode": "delete" })).await.is_err());
    assert!(
        fx.call(json!({ "mode": "apply", "folder": "/" }))
            .await
            .is_err()
    );

    for authority in ["{\"authority\":\"files\"}", "", "[]"] {
        fx.write(".factory/workspace.json", authority);
        let refused = fx.call(apply.clone()).await.unwrap();
        assert_eq!(refused["error"], "files_in_charge");
    }
    fs::remove_file(fx.root.join(".factory/workspace.json")).unwrap();
    assert_eq!(fx.call(apply).await.unwrap()["error"], "files_in_charge");
    assert!(fx.exists("knowledgebase/a.md"));
    assert!(fx.stored("knowledgebase/a.md").await.is_none());
}

#[tokio::test]
async fn a_damaged_record_deletes_nothing_unasked_and_a_second_run_finishes() {
    let fx = Fixture::new();
    fx.put(GUIDE, "ours\n").await;
    fx.deliver(GUIDE, "package\n", true);
    fx.write(".factory/knowledge-sync.json", "{ broken");
    fx.write(
        "knowledgebase/b.md",
        "token: ghp_0123456789abcdefghijABCDEFGHIJ012345\n",
    );
    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(report["flagged"], json!(["knowledgebase/b.md"]));
    assert!(fx.exists(GUIDE) && !fx.exists("knowledgebase/b.md"));
    assert_eq!(fx.stored(GUIDE).await.as_deref(), Some("ours\n"));

    let choices = json!([choice(&fx.note(GUIDE).await, "stored")]);
    let report = fx
        .call(json!({ "mode": "apply", "choices": choices }))
        .await
        .unwrap();
    assert_eq!(report["folder_deleted"], true);
    let again = fx.call(json!({ "mode": "apply" })).await.unwrap();
    assert_eq!(
        (&again["stored"], &again["folder_deleted"]),
        (&json!([]), &json!(true))
    );
}

#[tokio::test]
async fn a_note_that_is_stored_but_not_searchable_is_indexed() {
    let fx = Fixture::new();
    let text = "# Security\n\nzebracorn\n";
    fx.put(GUIDE, text).await;
    fx.write(GUIDE, text);

    let report = fx.call(json!({ "mode": "apply" })).await.unwrap();

    assert_eq!(report["already_same"], 1, "{report}");
    let hits = search_kb(fx.repo.db().as_ref(), "zebracorn", vec![], None, 5)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
}
