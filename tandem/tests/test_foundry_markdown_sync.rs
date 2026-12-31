use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::{Repo, sha256_hex};
use tandem::foundry::store::sync::{
    MAX_MARKDOWN_BYTES, MarkdownSync, Section, SyncError, WriteBack,
};

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("foundry-sync-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root.join(rel)).unwrap()
    }

    fn sync(&self) -> (MarkdownSync<FakeFoundryDb>, Repo<FakeFoundryDb>) {
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        (MarkdownSync::new(repo.clone(), &self.root), repo)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn task(code: &str, paths: &str, depends: &str) -> String {
    format!(
        "# {code}: Title of {code}\n\n## Description\nText.\n\n```text\n## Not A Section\n- [ ] not a box\n```\n\n## Objectives\n- [ ] first\n- [x] second\n\n## Affected Paths\n{paths}\n\n## Depends On\n{depends}\n\n## Verify\n`cargo test {code}`\n\n## Testing (TDD)\n- [ ] tests\n\n## Security\n- [ ] audited\n\n## Status\n- [ ] Pending\n"
    )
}

const IMPL: &str = "# Implementation Plan: Demo\n\n## Timeline\n- **t-001**: First (Pending)\n- **t-002**: Second (Pending)\n\n## Tasks\n- [ ] t-001: [New Feature] First\n- [ ] t-002: [New Feature] Second\n";

const SPRINT: &str = "# Sprint s-001: Demo\n\n## Metadata\n- **Sprint**: s-001-demo\n- **Status**: open\n\n## Prioritized Scope (MoSCoW & RICE)\n\n| Phase | Title |\n|---|---|\n| p-001-demo | Demo |\n";

const PHASE: &str = "specs/p-001-demo";
const T1: &str = "specs/p-001-demo/t-001.md";
const IMPL_PATH: &str = "specs/p-001-demo/impl.md";
const SPRINT_PATH: &str = "sprints/s-001-demo/sprint.md";

fn demo() -> Workspace {
    let ws = Workspace::new();
    ws.write(IMPL_PATH, IMPL);
    ws.write(T1, &task("t-001", "- `src/a.rs`\n- `./src/b/`", "- None"));
    ws.write(
        &format!("{PHASE}/t-002.md"),
        &task("t-002", "- `src/c.rs`", "- t-001\n- p-000 merged"),
    );
    ws.write(SPRINT_PATH, SPRINT);
    ws
}

#[tokio::test]
async fn directory_layout_syncs_tasks_progress_and_sprint() {
    let ws = demo();
    let (sync, repo) = ws.sync();
    let report = sync.sync_all().await.unwrap();
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    assert_eq!(report.diff.added, ["p-001-demo/t-001", "p-001-demo/t-002"]);

    let first: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(first.title, "Title of t-001");
    assert_eq!(first.owned_paths, ["src/a.rs", "src/b"]);
    assert_eq!(first.verify_cmd.as_deref(), Some("cargo test t-001"));
    assert_eq!((first.objectives_done, first.objectives_total), (1, 2));
    assert_eq!(first.progress_pct, 50.0);
    assert_eq!(first.sprint.as_deref(), Some("s-001-demo"));
    assert_eq!(first.content_hash, Some(sha256_hex(ws.read(T1).as_bytes())));
    let second: TaskRecord = repo.get("p-001-demo/t-002").await.unwrap().unwrap();
    assert_eq!(second.depends_on, ["t-001"]);

    let sprint: SprintRecord = repo.get("s-001-demo").await.unwrap().unwrap();
    assert_eq!(
        (sprint.status.as_str(), sprint.progress_pct),
        ("open", 50.0)
    );
    let spec: SpecRecord = repo.get("p-001-demo").await.unwrap().unwrap();
    assert_eq!(spec.file_path, IMPL_PATH);

    let again = sync.sync_all().await.unwrap();
    assert!(again.diff.is_empty(), "{:?}", again.diff);
}

#[tokio::test]
async fn manual_edit_records_old_and_new_sha256() {
    let ws = demo();
    let (sync, repo) = ws.sync();
    sync.sync_all().await.unwrap();
    let old = sha256_hex(ws.read(T1).as_bytes());
    ws.write(T1, &ws.read(T1).replace("Title of t-001", "Renamed"));
    let new = sha256_hex(ws.read(T1).as_bytes());

    let diff = sync.sync_all().await.unwrap().diff;
    assert_eq!(diff.updated, ["p-001-demo/t-001"]);
    let change = diff.files.iter().find(|f| f.path == T1).unwrap();
    assert_eq!(change.old_hash.as_ref(), Some(&old));
    assert_eq!(change.new_hash.as_ref(), Some(&new));
    let audit = repo.list::<AuditRecord>().await.unwrap();
    let entry = audit.iter().find(|a| a.subject == T1).unwrap();
    assert_eq!(entry.actor.kind, ActorKind::System);
    assert_eq!(entry.details["old_sha256"], old.as_str());
    assert_eq!(entry.details["new_sha256"], new.as_str());
}

#[tokio::test]
async fn resync_keeps_runtime_fields_and_handles_removed_tasks() {
    let ws = demo();
    let (sync, repo) = ws.sync();
    sync.sync_all().await.unwrap();
    let mut first: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    first.status = TaskStatus::Coding;
    first.retry_count = 2;
    first.review_rounds = 1;
    first.worktree_path = Some(".factory/worktrees/x".into());
    first.branch_name = Some("foundry/x".into());
    repo.put(first).await.unwrap();

    ws.write(T1, &ws.read(T1).replace("Title of t-001", "Edited"));
    sync.sync_all().await.unwrap();
    let first: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(first.title, "Edited");
    assert_eq!(first.status, TaskStatus::Coding);
    assert_eq!((first.retry_count, first.review_rounds), (2, 1));
    assert_eq!(first.worktree_path.as_deref(), Some(".factory/worktrees/x"));
    assert_eq!(first.branch_name.as_deref(), Some("foundry/x"));

    fs::remove_file(ws.root.join(format!("{PHASE}/t-002.md"))).unwrap();
    let diff = sync.sync_all().await.unwrap().diff;
    assert_eq!(diff.removed, ["p-001-demo/t-002"]);
    assert!(
        repo.get::<TaskRecord>("p-001-demo/t-002")
            .await
            .unwrap()
            .is_none()
    );

    fs::remove_file(ws.root.join(T1)).unwrap();
    let diff = sync.sync_all().await.unwrap().diff;
    assert_eq!(diff.orphaned, ["p-001-demo/t-001"]);
    assert!(
        repo.get::<TaskRecord>("p-001-demo/t-001")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_task_blocked_on_a_pending_question_stays_blocked_until_it_is_settled() {
    let ws = demo();
    let (sync, repo) = ws.sync();
    sync.sync_all().await.unwrap();
    let mut first: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    first.status = TaskStatus::BlockedUser;
    repo.put(first).await.unwrap();
    let mut question = QuestionRecord {
        id: "q-1".into(),
        sprint: None,
        task: Some("p-001-demo/t-001".into()),
        kind: QuestionKind::Decision,
        prompt: "Drop the table?".into(),
        options: vec!["Drop".into(), "Keep".into()],
        answer: None,
        kb_checked_paths: Vec::new(),
        kb_vagueness_reason: None,
        status: QuestionStatus::Pending,
        actor: Actor {
            kind: ActorKind::Agent,
            id: "slot-1".into(),
        },
        severity: Some(QuestionSeverity::Destructive),
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    };
    repo.put(question.clone()).await.unwrap();

    sync.sync_all().await.unwrap();
    let blocked: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(blocked.status, TaskStatus::BlockedUser);

    question.status = QuestionStatus::Answered;
    question.answer = Some("Keep".into());
    repo.put(question).await.unwrap();
    sync.sync_all().await.unwrap();
    let freed: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(
        freed.status,
        TaskStatus::Queued,
        "the Markdown decides once nothing is asked"
    );
}

#[tokio::test]
async fn flat_layout_syncs() {
    let ws = Workspace::new();
    ws.write(
        "specs/004-auth.md",
        "# Auth\n\n## Tasks\n\n### t-001: Login\n- **Owned Paths**: `src/login.rs`, `src/auth/`\n- **Depends On**: None\n- **Verify**: `cargo test login`\n- [x] form\n- [ ] session\n\n### t-002: Logout\n- **Owned Paths**: `src/logout.rs`\n- **Depends On**: t-001\n- **Status**: In Progress\n- [ ] clear\n",
    );
    ws.write(
        "sprints/sprint-04.md",
        "# Sprint 4\n\n- **Status**: locked\n\n- 004-auth\n",
    );
    let (sync, repo) = ws.sync();
    let report = sync.sync_all().await.unwrap();
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    let login: TaskRecord = repo.get("004-auth/t-001").await.unwrap().unwrap();
    assert_eq!(login.owned_paths, ["src/login.rs", "src/auth"]);
    assert_eq!((login.objectives_done, login.objectives_total), (1, 2));
    assert_eq!(login.sprint.as_deref(), Some("sprint-04"));
    let logout: TaskRecord = repo.get("004-auth/t-002").await.unwrap().unwrap();
    assert_eq!(logout.depends_on, ["t-001"]);
    assert_eq!(logout.status, TaskStatus::Coding);
    let sprint: SprintRecord = repo.get("sprint-04").await.unwrap().unwrap();
    assert_eq!(sprint.status, "locked");
}

async fn rejection(ws: &Workspace) -> SyncError {
    let (sync, repo) = ws.sync();
    let mut report = sync.sync_all().await.unwrap();
    assert_eq!(report.rejected.len(), 1, "{:?}", report.rejected);
    assert!(repo.list::<TaskRecord>().await.unwrap().is_empty());
    report.rejected.remove(0).1
}

#[tokio::test]
async fn cyclic_dag_rejected() {
    let ws = demo();
    ws.write(T1, &task("t-001", "- `src/a.rs`", "- t-002"));
    assert!(matches!(rejection(&ws).await, SyncError::Cycle(tasks) if tasks.len() == 2));

    ws.write(T1, &task("t-001", "- `src/a.rs`", "- t-009"));
    assert!(matches!(
        rejection(&ws).await,
        SyncError::DanglingDependency { .. }
    ));
}

#[tokio::test]
async fn markdown_owned_paths_traversal_rejected() {
    let ws = demo();
    for path in [
        "../../../etc/passwd",
        "src/../../x",
        "%2e%2e/secret",
        "src/%2E%2E%2Fx",
        "/etc/passwd",
        "~/x",
        "C:\\windows",
        "src\\..\\..\\x",
    ] {
        ws.write(T1, &task("t-001", &format!("- `{path}`"), "- None"));
        let error = rejection(&ws).await;
        assert!(
            matches!(error, SyncError::UnsafePath { .. }),
            "{path}: {error:?}"
        );
    }
}

#[tokio::test]
async fn protected_owned_paths_rejected() {
    let ws = demo();
    for path in [
        ".git/config",
        ".factory/state.db",
        ".agent-workspace/factory/events.jsonl",
        "./.GIT/hooks",
        "vendor/lib/.git",
        ".",
    ] {
        ws.write(T1, &task("t-001", &format!("- `{path}`"), "- None"));
        let error = rejection(&ws).await;
        assert!(
            matches!(error, SyncError::UnsafePath { .. }),
            "{path}: {error:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_markdown_and_owned_paths_are_rejected() {
    let ws = demo();
    let outside = Workspace::new();
    std::os::unix::fs::symlink(&outside.root, ws.root.join("escape")).unwrap();
    ws.write(T1, &task("t-001", "- `escape/file`", "- None"));
    assert!(matches!(rejection(&ws).await, SyncError::UnsafePath { .. }));

    outside.write("t.md", &task("t-001", "- `src/a.rs`", "- None"));
    fs::remove_file(ws.root.join(T1)).unwrap();
    std::os::unix::fs::symlink(outside.root.join("t.md"), ws.root.join(T1)).unwrap();
    assert!(matches!(rejection(&ws).await, SyncError::Symlink(_)));
}

#[tokio::test]
async fn oversized_markdown_rejected() {
    let ws = demo();
    let padding = "x".repeat(MAX_MARKDOWN_BYTES as usize);
    ws.write(
        T1,
        &format!("{}\n{padding}", task("t-001", "- `a`", "- None")),
    );
    assert!(matches!(rejection(&ws).await, SyncError::TooLarge(_)));

    let tasks: String = (0..501)
        .map(|n| format!("### t-{n:03}: T\n- [ ] x\n"))
        .collect();
    let flat = Workspace::new();
    flat.write("specs/001-big.md", &tasks);
    assert!(matches!(rejection(&flat).await, SyncError::TooManyTasks(_)));
}

#[tokio::test]
async fn one_bad_spec_does_not_block_the_others() {
    let ws = demo();
    ws.write(
        "specs/002-bad.md",
        "### t-001: X\n- **Depends On**: t-001\n- [ ] x\n",
    );
    let (sync, repo) = ws.sync();
    let report = sync.sync_all().await.unwrap();
    assert_eq!(report.rejected.len(), 1);
    assert_eq!(report.rejected[0].0, "specs/002-bad.md");
    assert_eq!(repo.list::<TaskRecord>().await.unwrap().len(), 2);
}

#[tokio::test]
async fn write_back_updates_markdown_and_database_without_a_false_edit() {
    let ws = demo();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(ws.root.join(T1), fs::Permissions::from_mode(0o644)).unwrap();
    }
    let (sync, repo) = ws.sync();
    sync.sync_all().await.unwrap();

    sync.write_back_checklist_and_status(WriteBack {
        spec: "p-001-demo".into(),
        task: "t-001".into(),
        ticks: vec![
            (Section::Objectives, 0),
            (Section::Testing, 0),
            (Section::Security, 0),
        ],
        status: Some(TaskStatus::PrOpen),
    })
    .await
    .unwrap();

    let file = ws.read(T1);
    assert!(file.contains("- [x] first\n- [x] second"));
    assert!(file.contains("- [x] tests"));
    assert!(file.contains("- [x] audited"));
    assert!(file.contains("## Status\n- [x] Done\n"));
    assert!(file.contains("```text\n## Not A Section\n- [ ] not a box\n```"));
    let plan = ws.read(IMPL_PATH);
    assert!(plan.contains("- **t-001**: First (Done)"));
    assert!(plan.contains("- [x] t-001: [New Feature] First"));
    assert!(plan.contains("- [ ] t-002: [New Feature] Second"));
    assert!(ws.read(SPRINT_PATH).contains("- **Progress**: 75%"));

    let record: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!((record.objectives_done, record.objectives_total), (2, 2));
    assert_eq!(record.status, TaskStatus::PrOpen);
    let sprint: SprintRecord = repo.get("s-001-demo").await.unwrap().unwrap();
    assert_eq!(sprint.progress_pct, 75.0);
    let diff = sync.sync_all().await.unwrap().diff;
    assert!(diff.is_empty(), "{diff:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(ws.root.join(T1)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }
}

#[tokio::test]
async fn a_status_report_never_moves_a_merged_task() {
    let ws = demo();
    let (sync, repo) = ws.sync();
    sync.sync_all().await.unwrap();
    let mut record: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    record.status = TaskStatus::Merged;
    repo.put(record).await.unwrap();

    sync.write_back_checklist_and_status(WriteBack {
        spec: "p-001-demo".into(),
        task: "t-001".into(),
        ticks: vec![(Section::Objectives, 0)],
        status: Some(TaskStatus::Coding),
    })
    .await
    .unwrap();

    let record: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(record.status, TaskStatus::Merged);
    assert!(ws.read(T1).contains("- [x] first"), "the tick is kept");
}

#[tokio::test]
async fn write_back_refuses_to_overwrite_an_unsynced_edit() {
    let ws = demo();
    let (sync, _repo) = ws.sync();
    sync.sync_all().await.unwrap();
    let edited = ws.read(T1).replace("Text.", "My new notes.");
    ws.write(T1, &edited);
    let request = |ticks| WriteBack {
        spec: "p-001-demo".into(),
        task: "t-001".into(),
        ticks,
        status: None,
    };
    let result = sync
        .write_back_checklist_and_status(request(vec![(Section::Objectives, 0)]))
        .await;
    assert!(matches!(result, Err(SyncError::Stale(_))), "{result:?}");
    assert_eq!(ws.read(T1), edited);

    sync.sync_all().await.unwrap();
    let missing = sync
        .write_back_checklist_and_status(request(vec![(Section::Objectives, 5)]))
        .await;
    assert!(matches!(missing, Err(SyncError::NoSuchItem(_))));
    assert_eq!(ws.read(T1), edited);
    let escape = sync
        .write_back_checklist_and_status(WriteBack {
            spec: "../..".into(),
            ..request(vec![])
        })
        .await;
    assert!(matches!(escape, Err(SyncError::NoSuchItem(_))));
}

#[tokio::test]
async fn context_roots_have_a_fingerprint_that_follows_edits() {
    let ws = demo();
    ws.write("knowledgebase/a.md", "one");
    ws.write("docs/b.md", "two");
    let (sync, _repo) = ws.sync();
    let first = sync.context_fingerprint().unwrap();
    assert_eq!(first, sync.context_fingerprint().unwrap());
    ws.write("knowledgebase/a.md", "changed");
    assert_ne!(first, sync.context_fingerprint().unwrap());
    assert_eq!(ws.read("knowledgebase/a.md"), "changed");

    let narrowed = sync.with_context_roots(vec![Path::new("docs").into()]);
    let docs_only = narrowed.context_fingerprint().unwrap();
    ws.write("knowledgebase/a.md", "again");
    assert_eq!(docs_only, narrowed.context_fingerprint().unwrap());
}
