//! Records saved in the real database, whose schema refuses unknown fields.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::local::SurrealKv;
use tandem::factory::redact::RedactContext;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::{Repo, sha256_hex};
use tandem::foundry::store::{FoundryDb, SurrealKvDb, Table};
use tandem::mcp::foundry_work::call_tool;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("idea_store_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn open(dir: &TempDir) -> (Arc<SurrealKvDb>, Repo<SurrealKvDb>) {
    let db = Arc::new(SurrealKvDb::open(&dir.0).await.unwrap());
    (db.clone(), Repo::new(db))
}

async fn close(db: Arc<SurrealKvDb>, repo: Repo<SurrealKvDb>) {
    drop(repo);
    Arc::into_inner(db).expect("still in use").close().await;
}

async fn tool(repo: &Repo<SurrealKvDb>, name: &str, args: Value) -> Value {
    let actor = Actor {
        kind: ActorKind::Agent,
        id: "orchestrator:s-1".to_string(),
    };
    let reply = call_tool(name, args, repo, actor, &RedactContext::default(), None)
        .await
        .unwrap_or_else(|(_, message)| panic!("{name}: {message}"));
    serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idea_is_created_edited_and_commented_and_survives_a_reopen() {
    let dir = TempDir::new();
    let (db, repo) = open(&dir).await;
    let created = tool(
        &repo,
        "foundry_idea_create",
        json!({ "title": "Auth v2", "text": "Rotate tokens" }),
    )
    .await;
    let id = created["idea"]["id"].as_str().unwrap().to_string();
    tool(
        &repo,
        "foundry_idea_comment",
        json!({ "id": id, "text": "Looks solid" }),
    )
    .await;
    tool(
        &repo,
        "foundry_idea_update",
        json!({ "id": id, "title": "Auth v3" }),
    )
    .await;
    close(db, repo).await;

    let (db, repo) = open(&dir).await;
    let idea = repo.get::<IdeaRecord>(&id).await.unwrap().unwrap();
    assert_eq!(idea.title, "Auth v3");
    assert_eq!(idea.comments.len(), 1);
    assert_eq!(idea.comments[0].text, "Looks solid");
    assert_eq!(idea.comments[0].author.id, "orchestrator:s-1");
    close(db, repo).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idea_saved_before_comments_existed_loads_and_takes_a_comment() {
    let dir = TempDir::new();
    let (db, repo) = open(&dir).await;
    close(db, repo).await;
    {
        let old = Surreal::new::<SurrealKv>(dir.0.join("state.db").as_path())
            .await
            .unwrap();
        old.use_ns("foundry").use_db("main").await.unwrap();
        old.query(
            "REMOVE FIELD comments ON idea;
             CREATE idea:`idea-1` CONTENT {
                title: 'Old', text: 'Old idea', status: 'INBOX', risks: [], options: [],
                task_ids: [], actor: { kind: 'user', id: 'dashboard' }, created_at: 1.0
             };",
        )
        .await
        .and_then(|response| response.check())
        .unwrap();
    }
    wait_for_release(&dir).await;

    let (db, repo) = open(&dir).await;
    let idea = repo.get::<IdeaRecord>("idea-1").await.unwrap().unwrap();
    assert!(idea.comments.is_empty());
    let commented = tool(
        &repo,
        "foundry_idea_comment",
        json!({ "id": "idea-1", "text": "Still wanted" }),
    )
    .await;
    assert_eq!(commented["idea"]["comments"][0]["text"], "Still wanted");
    close(db, repo).await;
}

async fn wait_for_release(dir: &TempDir) {
    let lock = dir.0.join("state.db").join("LOCK");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match std::fs::OpenOptions::new().write(true).open(&lock) {
            Ok(file) if file.try_lock().is_err() => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            _ => return,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn comments_that_are_not_a_list_of_objects_are_refused() {
    let dir = TempDir::new();
    let (db, repo) = open(&dir).await;
    for comments in [json!("text"), json!(["text"])] {
        let doc = json!({
            "title": "t", "text": "t", "status": "INBOX", "options": [], "comments": comments,
            "actor": { "kind": "user", "id": "u" }, "created_at": 1.0,
        });
        assert!(db.upsert(Table::Idea, "idea-1", doc).await.is_err());
    }
    close(db, repo).await;
}

/// Saves `fields` as an `R` and reads it back. Every field must hold a value, so
/// a field added to a record has to be added here, where the schema checks it.
async fn save<R>(repo: &Repo<SurrealKvDb>, saved: &mut BTreeSet<&'static str>, mut fields: Value)
where
    R: Record + Serialize + DeserializeOwned + PartialEq + Debug + Clone,
{
    let table = R::TABLE.name();
    fields["id"] = json!("main");
    let record: R = serde_json::from_value(fields).unwrap_or_else(|e| panic!("{table}: {e}"));
    for (field, value) in serde_json::to_value(&record).unwrap().as_object().unwrap() {
        assert!(
            !value.is_null() && value.as_array().is_none_or(|items| !items.is_empty()),
            "{table}.{field} has no value in this test"
        );
    }
    repo.put(record.clone())
        .await
        .unwrap_or_else(|e| panic!("{table}: {e}"));
    assert_eq!(
        repo.get::<R>("main").await.unwrap(),
        Some(record),
        "{table}"
    );
    saved.insert(table);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_record_saves_with_all_its_fields() {
    let dir = TempDir::new();
    let (db, repo) = open(&dir).await;
    let actor = json!({ "kind": "user", "id": "u" });
    let hash = sha256_hex(b"body");
    let mut saved = BTreeSet::new();
    let s = &mut saved;

    save::<FactoryState>(&repo, s, json!({
        "status": "HOTFIX_PREEMPT", "current_spec": "p-1", "current_sprint": "s-1", "max_workers": 3,
        "preempt_stack": [{
            "sprint_id": "s-1", "spec_id": "p-1", "paused_tasks": ["t-1"], "paused_at": 1.0,
            "phase": "PLANNING", "hotfix_id": "h-1",
            "checkpoints": [{ "task": "t-1", "branch": "b", "sha": "abc" }],
        }],
        "paused": true, "legacy_imported": true, "rebase_due": ["t-1"],
    })).await;
    let plan = json!({
        "file_path": "specs/p-1/impl.md", "content_hash": hash, "status": "Pending",
        "progress_pct": 50.0, "is_hotfix": true, "staging_url": "https://example.com", "synced_at": 1.0,
    });
    save::<SpecRecord>(&repo, s, plan.clone()).await;
    save::<SprintRecord>(&repo, s, plan).await;
    save::<TaskRecord>(&repo, s, json!({
        "spec": "p-1", "sprint": "s-1", "code": "t-1", "title": "Task", "file_path": "t-1.md",
        "content_hash": hash, "owned_paths": ["src"], "depends_on": ["t-0"], "verify_cmd": "true",
        "status": "CODING", "objectives_done": 1, "objectives_total": 2, "progress_pct": 50.0,
        "worktree_path": "w", "branch_name": "b", "retry_count": 1, "review_rounds": 1,
        "repo_id": "web", "room_id": "FORGE", "assignee": "slot-1",
    })).await;
    save::<QuestionRecord>(&repo, s, json!({
        "sprint": "s-1", "task": "t-1", "kind": "DECISION", "prompt": "Which?", "options": ["a"],
        "answer": "a", "kb_checked_paths": ["kb.md"], "kb_vagueness_reason": "vague",
        "status": "ANSWERED", "actor": actor, "severity": "CRITICAL", "progress_pct": 10,
        "resolved_at": 1.0, "repo_id": "web", "room_id": "FORGE", "priority": "high",
    })).await;
    save::<AgentSlot>(&repo, s, json!({
        "slot_index": 90, "dwarf_name": "Gimli", "dwarf_role": "Smith", "tech_role": "Coder",
        "role": "CODER", "status": "WORKING", "current_task": "t-1", "pid": 1, "heartbeat_at": 1.0,
        "room": "FORGE", "pos_x": 1, "pos_y": 1, "activity": "Coding", "mood": "calm",
        "last_task": "t-0", "prs_merged": 1, "repo_id": "web", "cli": "claude", "model": "opus",
        "tools": ["Read"], "bubble": "Hi", "convo_log": ["Hi"], "idle_since": 1.0, "despawned_at": 1.0,
    })).await;
    save::<StaffingRecord>(&repo, s, json!({ "revision": 1 })).await;
    save::<WorkerRunRecord>(&repo, s, json!({
        "task": "t-1", "sprint": "s-1", "runner_type": "LOCAL_WORKTREE", "external_run_id": "1",
        "status": "done", "tokens_used": 1, "cost_usd": 0.5, "log_path": "l", "failure_kind": "UNKNOWN",
        "route": "claude", "cost_source": "reported",
    })).await;
    save::<PullRequestRecord>(&repo, s, json!({
        "task": "t-1", "provider": "github", "pr_number": 1, "url": "https://example.com/1",
        "head_branch": "b", "head_sha": "abc", "ci_status": "PASSED", "review_status": "APPROVED",
        "staging_status": "NONE", "state": "OPEN", "review_rounds": 1, "open_review_issues": 1,
        "waiting_ci_since": 1.0, "title": "PR", "author": "u", "repo_id": "web", "room_id": "DEPOT",
        "merge_set": "m", "merge_order": 1, "additions": 1, "deletions": 1, "diff_preview": "+a",
    })).await;
    save::<KbQueryCacheRecord>(&repo, s, json!({
        "query_hash": "q", "query_text": "How?", "kb_fingerprint": "f", "resolution": "RESOLVED",
        "answer": "So", "cited_paths": ["kb.md"], "created_at": 1.0, "expires_at": 2.0,
    })).await;
    save::<AgentMessageRecord>(
        &repo,
        s,
        json!({
            "from_slot": 1, "to_slot": 2, "sprint": "s-1", "task": "t-1", "kind": "HANDOFF",
            "payload": { "note": { "deep": 1 } }, "status": "UNREAD", "created_at": 1.0,
        }),
    )
    .await;
    save::<AuditRecord>(&repo, s, json!({
        "at": 1.0, "actor": actor, "action": "a", "subject": "s", "details": { "deep": { "er": 1 } },
    })).await;
    save::<TokenLedgerRecord>(&repo, s, json!({
        "run": "r-1", "task": "t-1", "sprint": "s-1", "slot": 1, "model": "m", "input_tokens": 1,
        "output_tokens": 1, "cache_read_tokens": 1, "cache_write_tokens": 1, "cost_usd": 0.5, "at": 1.0,
        "route": "claude", "cost_source": "reported", "price_checked_on": "2026-12-01",
    })).await;
    save::<ReviewCycleRecord>(
        &repo,
        s,
        json!({
            "task": "t-1", "pull_request": "pr-1", "head_sha": "abc", "round": 1, "verdict": "PASS",
            "blocking_issues": 0, "summary": "Fine", "reviewer_slot": 1, "at": 1.0,
        }),
    )
    .await;
    save::<DeployRunRecord>(&repo, s, json!({
        "sprint": "s-1", "status": "HEALTHY", "workflow": "deploy", "external_run_id": "1",
        "health_url": "https://example.com", "http_status": 200, "version": "1", "error_log": "none",
        "started_at": 1.0, "finished_at": 2.0,
    })).await;
    save::<IdeaRecord>(&repo, s, json!({
        "title": "Idea", "text": "Text", "status": "CHOSEN", "feasibility_path": "f.md",
        "verdict": "GO", "effort": "2 days", "risks": ["r"], "options": ["o"], "chosen_option": 0,
        "spec": "p-1", "sprint": "s-1", "task_ids": ["t-1"],
        "comments": [{ "id": "cmt-1", "author": actor, "text": "Good", "created_at": 1.0 }],
        "actor": actor, "created_at": 1.0,
    })).await;
    save::<DocumentRecord>(&repo, s, json!({
        "kind": "spec_task", "body": "body", "media_type": "text/markdown", "content_hash": hash,
        "revision": 1, "deleted": true, "meta": { "deep": { "er": 1 } }, "updated_by": actor,
        "updated_at": 1.0,
    })).await;
    save::<DocumentRevisionRecord>(&repo, s, json!({
        "document": "main", "revision": 1, "body": "body", "content_hash": hash, "deleted": true,
        "actor": actor, "at": 1.0,
    })).await;
    save::<WorkspaceMetaRecord>(&repo, s, json!({
        "authority": "store", "workspace_id": "w", "migrated_at": 1.0, "migration": { "deep": { "er": 1 } },
    })).await;
    save::<RepoRecord>(
        &repo,
        s,
        json!({
            "name": "web", "path": "/w", "stack": "rust", "branch": "trunk", "color": "cyan",
            "ci_status": "PASSED", "is_symlink": true,
        }),
    )
    .await;
    save::<FoundryTuiState>(&repo, s, json!({
        "selected_kind": "idea", "selected_id": "main", "focus_sprint": "s-1", "focus_spec": "p-1",
        "focus_task": "t-1", "last_room_event": "e",
    })).await;

    // Written as plain JSON by the migration and the search index, not as records.
    for table in [Table::SchemaVersion, Table::KbChunk, Table::DocLink] {
        saved.insert(table.name());
    }
    let all: BTreeSet<_> = Table::ALL.iter().map(|table| table.name()).collect();
    assert_eq!(saved, all, "a table has no record in this test");
    close(db, repo).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_is_linked_only_from_the_feasibility_folder() {
    let dir = TempDir::new();
    let (db, repo) = open(&dir).await;
    let created = tool(
        &repo,
        "foundry_idea_create",
        json!({ "title": "Dark mode", "text": "Please" }),
    )
    .await;
    let id = created["idea"]["id"].as_str().unwrap().to_string();

    let linked = tool(
        &repo,
        "foundry_idea_update",
        json!({ "id": id, "feasibility_path": "specs/feasibility/2027-01-01-dark-mode.md" }),
    )
    .await;
    assert_eq!(
        linked["idea"]["feasibility_path"],
        "specs/feasibility/2027-01-01-dark-mode.md"
    );

    for bad in [
        "specs/p-001-app/impl.md",
        "specs/feasibility/../p-001-app/impl.md",
        "specs/feasibility/notes.txt",
        "/etc/passwd",
    ] {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "orchestrator:s-1".to_string(),
        };
        let refused = call_tool(
            "foundry_idea_update",
            json!({ "id": id, "feasibility_path": bad }),
            &repo,
            actor,
            &RedactContext::default(),
            None,
        )
        .await;
        assert!(refused.is_err(), "{bad}: {refused:?}");
    }
    let idea = repo.get::<IdeaRecord>(&id).await.unwrap().unwrap();
    assert_eq!(
        idea.feasibility_path.as_deref(),
        Some("specs/feasibility/2027-01-01-dark-mode.md")
    );
    close(db, repo).await;
}
