#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use common::TempDir;
use tandem::foundry::git::GitManager;
use tandem::foundry::git::worktrees::SystemGit;
use tandem::foundry::orchestrator::recovery::{KEEP, REMOVED, Recovery};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};

const SPRINT: &str = "s-001-demo";

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    code: PathBuf,
    repo: Repo<FakeFoundryDb>,
    git: Arc<GitManager<SystemGit>>,
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new();
    let root = tmp.path().canonicalize().unwrap();
    let code = root.join("code");
    fs::create_dir_all(&code).unwrap();
    git(&code, &["init", "-q", "-b", "trunk"]);
    git(&code, &["config", "user.name", "t"]);
    git(&code, &["config", "user.email", "t@example.com"]);
    fs::write(code.join("README.md"), "demo\n").unwrap();
    git(&code, &["add", "README.md"]);
    git(&code, &["commit", "-qm", "init"]);
    bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let git = Arc::new(GitManager::new(
        code.clone(),
        root.join(".factory"),
        SystemGit,
    ));
    Fixture {
        _tmp: tmp,
        root,
        code,
        repo,
        git,
    }
}

fn task(code: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: format!("p-001-demo/{code}"),
        spec: Some("p-001-demo".into()),
        sprint: Some(SPRINT.into()),
        code: code.into(),
        title: code.into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 1,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: None,
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn started(id: &str, task: &str) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        task: task.into(),
        sprint: Some(SPRINT.into()),
        runner_type: RunnerType::LocalWorktree,
        external_run_id: None,
        status: "STARTED".into(),
        tokens_used: 0,
        cost_usd: 0.0,
        log_path: None,
        failure_kind: None,
        route: None,
        cost_source: None,
    }
}

fn slot(index: u32, task: Option<&str>, pid: Option<u32>) -> AgentSlot {
    AgentSlot {
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: "Urist".into(),
        dwarf_role: "miner".into(),
        tech_role: "backend".into(),
        role: Some(SlotRole::Coder),
        status: if task.is_some() {
            SlotStatus::Working
        } else {
            SlotStatus::IdlePub
        },
        current_task: task.map(String::from),
        pid,
        heartbeat_at: None,
        room: "forge".into(),
        pos_x: 0,
        pos_y: 0,
        activity: String::new(),
        mood: String::new(),
        last_task: None,
        prs_merged: 0,
        repo_id: None,
        cli: None,
        model: None,
        tools: Vec::new(),
        bubble: None,
        convo_log: Vec::new(),
        idle_since: None,
        despawned_at: None,
    }
}

impl Fixture {
    fn recovery(&self) -> Recovery<FakeFoundryDb, SystemGit> {
        Recovery::new(self.repo.clone(), self.git.clone())
    }

    /// A task coding in its own worktree, as the supervisor leaves it.
    async fn coding(&self, code: &str) -> PathBuf {
        let mut record = task(code, TaskStatus::Coding);
        let slug = format!("p-001-{code}");
        let worktree = self.git.coding(SPRINT, &slug, "trunk").unwrap();
        record.worktree_path = Some(worktree.path.display().to_string());
        record.branch_name = Some(worktree.branch.clone());
        self.repo.put(record).await.unwrap();
        worktree.path
    }

    async fn task(&self, code: &str) -> TaskRecord {
        self.repo
            .get(&format!("p-001-demo/{code}"))
            .await
            .unwrap()
            .unwrap()
    }

    async fn actions(&self) -> Vec<String> {
        let audit: Vec<AuditRecord> = self.repo.list().await.unwrap();
        audit.into_iter().map(|a| a.action).collect()
    }
}

#[tokio::test]
async fn stale_slots_are_cleared_and_a_reused_pid_is_never_signalled() {
    let fx = fixture().await;
    let mut reused = Command::new("sleep").arg("30").spawn().unwrap();
    fx.repo
        .put(slot(1, Some("p-001-demo/t-001"), Some(reused.id())))
        .await
        .unwrap();
    fx.repo.put(slot(2, None, None)).await.unwrap();

    let report = fx.recovery().run().await.unwrap();

    assert_eq!(report.slots_cleared, ["slot-1"]);
    let cleared: AgentSlot = fx.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(cleared.status, SlotStatus::IdlePub);
    assert_eq!((cleared.pid, cleared.current_task), (None, None));
    assert_eq!(cleared.last_task.as_deref(), Some("p-001-demo/t-001"));
    assert!(
        reused.try_wait().unwrap().is_none(),
        "the process was not signalled"
    );
    reused.kill().unwrap();
    let _ = reused.wait();
    let audit: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    let row = audit
        .iter()
        .find(|a| a.action == "recovery.slot_cleared")
        .unwrap();
    assert_eq!(row.details["pid"], reused.id());
}

#[tokio::test]
async fn started_runs_close_preempted_when_their_work_is_kept_and_failed_otherwise() {
    let fx = fixture().await;
    let dirty = fx.coding("t-001").await;
    fx.coding("t-002").await;
    fs::write(dirty.join("half.rs"), "pub fn half() {}\n").unwrap();
    fx.repo
        .put(started("run-1", "p-001-demo/t-001"))
        .await
        .unwrap();
    fx.repo
        .put(started("run-2", "p-001-demo/t-002"))
        .await
        .unwrap();

    let report = fx.recovery().run().await.unwrap();

    let mut closed = report.runs_closed.clone();
    closed.sort();
    assert_eq!(
        closed,
        [
            ("run-1".to_string(), "PREEMPTED".to_string()),
            ("run-2".to_string(), "FAILED".to_string())
        ]
    );
    assert!(git(&dirty, &["status", "--porcelain"]).trim().is_empty());
    assert!(git(&dirty, &["log", "-1", "--format=%s"]).contains("checkpoint after a restart"));
    for code in ["t-001", "t-002"] {
        let task = fx.task(code).await;
        assert_eq!(task.status, TaskStatus::Queued, "{code}");
        assert!(
            Path::new(task.worktree_path.as_deref().unwrap()).is_dir(),
            "{code}"
        );
    }
    let run: WorkerRunRecord = fx.repo.get("run-1").await.unwrap().unwrap();
    assert_eq!(run.status, "PREEMPTED");
}

#[tokio::test]
async fn orphaned_worktrees_go_when_clean_and_stay_with_a_question_when_dirty() {
    let fx = fixture().await;
    let clean = fx.git.coding(SPRINT, "p-009-gone-t-001", "trunk").unwrap();
    let dirty = fx.git.coding(SPRINT, "p-009-gone-t-002", "trunk").unwrap();
    fs::write(dirty.path.join("notes.md"), "keep me\n").unwrap();
    let head = git(&fx.code, &["rev-parse", "trunk"]);
    let review = fx.git.review(12, head.trim()).unwrap();

    let report = fx.recovery().run().await.unwrap();

    let mut removed = report.worktrees_removed.clone();
    removed.sort();
    let mut expected = vec![clean.path.clone(), review.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(!clean.path.exists() && !review.exists());
    assert_eq!(report.worktrees_kept, std::slice::from_ref(&dirty.path));
    assert!(dirty.path.join("notes.md").is_file(), "the work is kept");
    assert!(
        git(&dirty.path, &["status", "--porcelain"])
            .trim()
            .is_empty()
    );
    let [question] = &report.questions[..] else {
        panic!("{report:?}")
    };
    let asked: QuestionRecord = fx.repo.get(question).await.unwrap().unwrap();
    assert_eq!(asked.status, QuestionStatus::Pending);
    assert_eq!(asked.options, [REMOVED, KEEP]);
    assert!(
        asked.prompt.contains(&dirty.path.display().to_string()),
        "{}",
        asked.prompt
    );
    assert!(asked.prompt.contains(&dirty.branch), "{}", asked.prompt);
    let actions = fx.actions().await;
    assert!(actions.iter().any(|a| a == "recovery.worktree_removed"));
    assert!(actions.iter().any(|a| a == "recovery.worktree_kept"));
}

#[tokio::test]
async fn a_worktree_at_a_tasks_own_path_is_adopted_by_the_task() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-003", TaskStatus::Queued))
        .await
        .unwrap();
    let found = fx.git.coding(SPRINT, "p-001-t-003", "trunk").unwrap();

    let report = fx.recovery().run().await.unwrap();

    assert_eq!(report.worktrees_adopted, std::slice::from_ref(&found.path));
    let adopted = fx.task("t-003").await;
    assert_eq!(
        adopted.worktree_path,
        Some(found.path.display().to_string())
    );
    assert_eq!(adopted.branch_name, Some(found.branch));
    assert!(found.path.is_dir());
}

#[tokio::test]
async fn a_link_among_the_worktrees_is_refused_and_never_followed() {
    let fx = fixture().await;
    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "mine\n").unwrap();
    let link = fx
        .root
        .join(".factory/worktrees/coding/s-001-demo-p-001-t-001");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(&outside, &link).unwrap();

    let report = fx.recovery().run().await.unwrap();

    assert_eq!(report.refused, std::slice::from_ref(&link));
    assert!(outside.join("precious.txt").is_file());
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(report.worktrees_removed.is_empty());
}

#[tokio::test]
async fn a_task_whose_worktree_is_gone_is_requeued_and_reopened_from_its_branch() {
    let fx = fixture().await;
    let path = fx.coding("t-004").await;
    fs::write(path.join("work.rs"), "pub fn work() {}\n").unwrap();
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-qm", "work"]);
    git(
        &fx.code,
        &["worktree", "remove", "--force", path.to_str().unwrap()],
    );

    let report = fx.recovery().run().await.unwrap();

    assert_eq!(report.tasks_requeued, ["p-001-demo/t-004"]);
    let requeued = fx.task("t-004").await;
    assert_eq!(requeued.status, TaskStatus::Queued);
    assert_eq!(requeued.worktree_path, None);
    assert!(requeued.branch_name.is_some(), "the branch is kept");
    let reopened = fx.git.reopen(SPRINT, "p-001-t-004").unwrap();
    assert_eq!(reopened.path, path);
    assert!(
        path.join("work.rs").is_file(),
        "the work comes back with the branch"
    );
}

#[tokio::test]
async fn nothing_outside_the_worktrees_folder_is_touched() {
    let fx = fixture().await;
    let elsewhere = fx.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let mut record = task("t-005", TaskStatus::Coding);
    record.worktree_path = Some(elsewhere.display().to_string());
    fx.repo.put(record).await.unwrap();

    fx.recovery().run().await.unwrap();

    assert!(
        elsewhere.is_dir(),
        "a recorded path outside .factory/worktrees stays"
    );
    assert!(git(&fx.code, &["branch", "--list", "trunk"]).contains("trunk"));
}

#[tokio::test]
async fn a_queued_task_pointing_at_a_vanished_worktree_forgets_it() {
    let fx = fixture().await;
    let path = fx.coding("t-006").await;
    fx.repo
        .update::<TaskRecord>("p-001-demo/t-006", |t| t.status = TaskStatus::Queued)
        .await
        .unwrap();
    git(
        &fx.code,
        &["worktree", "remove", "--force", path.to_str().unwrap()],
    );

    let report = fx.recovery().run().await.unwrap();

    assert_eq!(report.tasks_requeued, ["p-001-demo/t-006"]);
    let queued = fx.task("t-006").await;
    assert_eq!(queued.status, TaskStatus::Queued);
    assert_eq!(
        queued.worktree_path, None,
        "the supervisor reopens it from the branch"
    );
}
