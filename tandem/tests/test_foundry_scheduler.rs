use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tandem::foundry::config::FactoryConfig;

use tandem::factory::broker::git::{AllowedGitSubcommand, GitError};
use tandem::foundry::git::worktrees::{GitRunner, SystemGit, WorktreeManager};
use tandem::foundry::orchestrator::scheduler::{
    Limits, MAX_RETRIES, TaskScheduler, path_prefix, paths_overlap, ready_tasks, task_slug,
};
use tandem::foundry::orchestrator::state_machine::OrchestratorError;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};

fn task(code: &str, status: TaskStatus, paths: &[&str], depends: &[&str]) -> TaskRecord {
    TaskRecord {
        id: format!("p-001-demo/{code}"),
        spec: Some("p-001-demo".into()),
        sprint: Some("s-001-demo".into()),
        code: code.into(),
        title: code.into(),
        file_path: None,
        content_hash: None,
        owned_paths: paths.iter().map(|p| p.to_string()).collect(),
        depends_on: depends.iter().map(|d| d.to_string()).collect(),
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 0,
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

fn limits(max_workers: usize) -> Limits {
    Limits {
        max_workers,
        reserve_reviewer: false,
        reserve_integrator: false,
    }
}

fn ready(tasks: &[TaskRecord], max_workers: usize) -> Vec<String> {
    ready_tasks(tasks, "s-001-demo", limits(max_workers))
}

#[test]
fn a_task_is_ready_only_when_every_dependency_is_merged() {
    let mut tasks = vec![
        task("t-001", TaskStatus::PrOpen, &["src/a"], &[]),
        task("t-002", TaskStatus::Queued, &["src/b"], &["t-001"]),
    ];
    assert!(ready(&tasks, 5).is_empty());
    tasks[0].status = TaskStatus::Merged;
    assert_eq!(ready(&tasks, 5), ["p-001-demo/t-002"]);

    tasks[1].depends_on = vec!["t-009".into()];
    assert!(ready(&tasks, 5).is_empty());
}

#[test]
fn only_pending_tasks_of_the_sprint_are_scheduled() {
    let mut other = task("t-003", TaskStatus::Queued, &["src/c"], &[]);
    other.sprint = Some("s-002-other".into());
    let tasks = vec![
        task("t-001", TaskStatus::Failed, &["src/a"], &[]),
        task("t-002", TaskStatus::BlockedUser, &["src/b"], &[]),
        other,
        task("t-004", TaskStatus::Queued, &["src/d"], &[]),
    ];
    assert_eq!(ready(&tasks, 5), ["p-001-demo/t-004"]);
}

#[test]
fn tasks_that_share_files_never_run_together() {
    let tasks = vec![
        task("t-001", TaskStatus::Queued, &["src/a.rs"], &[]),
        task("t-002", TaskStatus::Queued, &["src/a.rs"], &[]),
        task("t-003", TaskStatus::Queued, &["src"], &[]),
        task("t-004", TaskStatus::Queued, &["docs/"], &[]),
        task("t-005", TaskStatus::Queued, &["docs/guide.md"], &[]),
        task("t-006", TaskStatus::Queued, &["lib"], &[]),
    ];
    assert_eq!(
        ready(&tasks, 9),
        ["p-001-demo/t-001", "p-001-demo/t-004", "p-001-demo/t-006"]
    );
}

#[test]
fn running_tasks_hold_their_paths() {
    let tasks = vec![
        task("t-001", TaskStatus::Coding, &["src/a"], &[]),
        task("t-002", TaskStatus::Queued, &["src/a/b.rs"], &[]),
        task("t-003", TaskStatus::Queued, &["src/other"], &[]),
    ];
    assert_eq!(ready(&tasks, 5), ["p-001-demo/t-003"]);
}

#[test]
fn path_overlap_is_decided_by_whole_components() {
    assert!(paths_overlap("src/a", "src/a"));
    assert!(paths_overlap("src", "src/a/b.rs"));
    assert!(paths_overlap("src/a/", "src/a/b.rs"));
    assert!(!paths_overlap("src/a", "src/ab"));
    assert!(!paths_overlap("src/a.rs", "src/a"));
    assert!(!paths_overlap("a", "b"));
}

#[test]
fn a_task_without_owned_paths_runs_alone() {
    let tasks = vec![
        task("t-001", TaskStatus::Queued, &[], &[]),
        task("t-002", TaskStatus::Queued, &["src/b"], &[]),
    ];
    assert_eq!(ready(&tasks, 5), ["p-001-demo/t-001"]);

    let running = vec![
        task("t-001", TaskStatus::Coding, &[], &[]),
        task("t-002", TaskStatus::Queued, &["src/b"], &[]),
    ];
    assert!(ready(&running, 5).is_empty());

    let busy = vec![
        task("t-001", TaskStatus::Coding, &["src/a"], &[]),
        task("t-002", TaskStatus::Queued, &[], &[]),
    ];
    assert!(ready(&busy, 5).is_empty());
}

#[test]
fn workers_are_capped_and_one_slot_is_kept_for_the_integrator() {
    let tasks: Vec<_> = (1..=6)
        .map(|n| {
            task(
                &format!("t-00{n}"),
                TaskStatus::Queued,
                &[&format!("src/{n}")],
                &[],
            )
        })
        .collect();
    assert_eq!(ready(&tasks, 3).len(), 3);
    assert_eq!(ready(&tasks, 0).len(), 0);
    let reserved = Limits {
        max_workers: 3,
        reserve_reviewer: false,
        reserve_integrator: true,
    };
    assert_eq!(ready_tasks(&tasks, "s-001-demo", reserved).len(), 2);

    let mut running = tasks.clone();
    running[0].status = TaskStatus::Coding;
    running[1].status = TaskStatus::Coding;
    assert_eq!(ready(&running, 3).len(), 1);
    assert_eq!(ready(&running, 2).len(), 0);
}

#[test]
fn globs_compare_by_their_fixed_prefix_and_a_bare_glob_covers_everything() {
    assert_eq!(path_prefix("src/**/*.rs"), "src");
    assert_eq!(path_prefix("./web/src/*.tsx"), "web/src");
    assert_eq!(path_prefix("docs/guide.md"), "docs/guide.md");
    assert_eq!(path_prefix("*.md"), "");
    assert!(paths_overlap("src/**/*.rs", "src/foundry/a.rs"));
    assert!(
        paths_overlap("web/{a,b}/x", "web/c"),
        "the brace is cut at web"
    );
    assert!(!paths_overlap("docs/*.md", "src/a.rs"));
    assert!(paths_overlap("*.rs", "anything/at/all"));

    let tasks = vec![
        task("t-001", TaskStatus::Coding, &["src/**/*.rs"], &[]),
        task("t-002", TaskStatus::Queued, &["src/foundry/a.rs"], &[]),
        task("t-003", TaskStatus::Queued, &["docs/*.md"], &[]),
    ];
    assert_eq!(ready(&tasks, 5), ["p-001-demo/t-003"]);
}

#[test]
fn unmerged_work_keeps_its_paths_and_only_live_runs_use_workers() {
    for holding in [
        TaskStatus::PrOpen,
        TaskStatus::InReview,
        TaskStatus::Remediating,
        TaskStatus::WaitingCi,
        TaskStatus::MergeReady,
    ] {
        let tasks = vec![
            task("t-001", holding, &["src/a.rs"], &[]),
            task("t-002", TaskStatus::Queued, &["src/a.rs"], &[]),
            task("t-003", TaskStatus::Queued, &["src/b.rs"], &[]),
        ];
        assert_eq!(ready(&tasks, 5), ["p-001-demo/t-003"], "{holding:?}");
    }
    let waiting_merge = vec![
        task("t-001", TaskStatus::MergeReady, &["src/a.rs"], &[]),
        task("t-002", TaskStatus::Queued, &["src/b.rs"], &[]),
    ];
    assert_eq!(
        ready(&waiting_merge, 1),
        ["p-001-demo/t-002"],
        "a merge wait runs nothing"
    );
    let in_review = vec![
        task("t-001", TaskStatus::InReview, &["src/a.rs"], &[]),
        task("t-002", TaskStatus::Queued, &["src/b.rs"], &[]),
    ];
    assert!(
        ready(&in_review, 1).is_empty(),
        "its run still holds a worker"
    );
}

#[test]
fn reviewer_and_integrator_slots_are_reserved_only_while_requests_wait_for_them() {
    let queued: Vec<_> = (1..=4)
        .map(|n| {
            task(
                &format!("t-00{n}"),
                TaskStatus::Queued,
                &[&format!("src/{n}")],
                &[],
            )
        })
        .collect();
    let both = Limits {
        max_workers: 4,
        reserve_reviewer: true,
        reserve_integrator: true,
    };
    assert_eq!(ready_tasks(&queued, "s-001-demo", both).len(), 2);
    let none = Limits {
        reserve_reviewer: false,
        reserve_integrator: false,
        ..both
    };
    assert_eq!(ready_tasks(&queued, "s-001-demo", none).len(), 4);
}

#[test]
fn the_ready_set_does_not_depend_on_input_order() {
    let mut tasks: Vec<_> = (1..=5)
        .map(|n| {
            task(
                &format!("t-00{n}"),
                TaskStatus::Queued,
                &[&format!("src/{n}")],
                &[],
            )
        })
        .collect();
    let forward = ready(&tasks, 3);
    tasks.reverse();
    assert_eq!(ready(&tasks, 3), forward);
}

#[test]
fn task_slugs_keep_tasks_of_different_specs_apart() {
    let mut first = task("t-001", TaskStatus::Queued, &[], &[]);
    first.spec = Some("p-039-agent-workspace-package".into());
    assert_eq!(task_slug(&first), "p-039-t-001");
    let mut second = first.clone();
    second.spec = Some("p-040-agent-workspace-package".into());
    assert_ne!(task_slug(&first), task_slug(&second));
    first.spec = None;
    assert_eq!(task_slug(&first), "t-001");
}

type Call = (String, Vec<String>, PathBuf);

#[derive(Clone, Default)]
struct RecordingGit {
    calls: Arc<Mutex<Vec<Call>>>,
}

impl GitRunner for RecordingGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError> {
        self.calls.lock().unwrap().push((
            subcommand.as_str().to_string(),
            args.iter().map(|a| a.to_string()).collect(),
            cwd.to_path_buf(),
        ));
        Ok(String::new())
    }
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("foundry-sched-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn manager(ws: &Workspace) -> (WorktreeManager<RecordingGit>, RecordingGit) {
    let factory = bootstrap::ensure_factory_layout(&ws.0).unwrap();
    let git = RecordingGit::default();
    (
        WorktreeManager::new(ws.0.join("repo"), factory, git.clone()),
        git,
    )
}

#[test]
fn a_worktree_gets_its_own_branch_under_the_factory_directory() {
    let ws = Workspace::new();
    let (manager, git) = manager(&ws);

    let created = manager
        .create("s-027-orchestrator", "p-039-t-001", "trunk")
        .unwrap();

    let root = fs::canonicalize(ws.0.join(".factory/worktrees")).unwrap();
    assert_eq!(
        created.path,
        root.join("wt-sprint-s-027-orchestrator-task-p-039-t-001")
    );
    assert_eq!(
        created.branch,
        "foundry/sprint-s-027-orchestrator-p-039-t-001"
    );
    let calls = git.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (subcommand, args, cwd) = &calls[0];
    assert_eq!(subcommand, "worktree");
    assert_eq!(
        args,
        &[
            "add",
            "-b",
            "foundry/sprint-s-027-orchestrator-p-039-t-001",
            "--",
            created.path.to_str().unwrap(),
            "trunk"
        ]
    );
    assert_eq!(cwd, &ws.0.join("repo"));
}

#[test]
fn malicious_task_id_rejected_before_git() {
    let ws = Workspace::new();
    let (manager, git) = manager(&ws);
    let long = "a".repeat(33);
    for bad in [
        "",
        "../escape",
        "a/b",
        "; ls",
        "$(whoami)",
        "`id`",
        "--force",
        "-b",
        "Upper",
        "a b",
        "a\nb",
        "naïve",
        "%2e%2e%2f",
        &long,
    ] {
        assert!(
            matches!(
                manager.create(bad, "t-001", "trunk"),
                Err(OrchestratorError::InvalidId(_))
            ),
            "sprint {bad:?}"
        );
        assert!(
            matches!(
                manager.create("s-001", bad, "trunk"),
                Err(OrchestratorError::InvalidId(_))
            ),
            "task {bad:?}"
        );
    }
    for bad_ref in [
        "",
        "--upload-pack=x",
        "-b",
        "a b",
        "a..b",
        "../x",
        "/abs",
        "a//b",
        "a;b",
        "x.lock",
        "a\nb",
    ] {
        assert!(
            matches!(
                manager.create("s-001", "t-001", bad_ref),
                Err(OrchestratorError::InvalidId(_))
            ),
            "ref {bad_ref:?}"
        );
    }
    assert!(git.calls.lock().unwrap().is_empty());
}

#[test]
fn a_worktree_is_never_created_twice_or_through_a_symlink() {
    let ws = Workspace::new();
    let (manager, git) = manager(&ws);
    manager.create("s-001", "t-001", "trunk").unwrap();
    fs::create_dir_all(ws.0.join(".factory/worktrees/wt-sprint-s-001-task-t-001")).unwrap();
    assert!(matches!(
        manager.create("s-001", "t-001", "trunk"),
        Err(OrchestratorError::AlreadyExists(_))
    ));
    assert_eq!(git.calls.lock().unwrap().len(), 1);

    let elsewhere = ws.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::remove_dir_all(ws.0.join(".factory/worktrees")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, ws.0.join(".factory/worktrees")).unwrap();
    assert!(matches!(
        manager.create("s-001", "t-002", "trunk"),
        Err(OrchestratorError::Unsafe(_))
    ));
    assert_eq!(git.calls.lock().unwrap().len(), 1);
}

#[test]
fn git_failures_are_reported_without_leaving_a_record_of_success() {
    struct Failing;
    impl GitRunner for Failing {
        fn run(&self, _: AllowedGitSubcommand, _: &[&str], _: &Path) -> Result<String, GitError> {
            Err(GitError::Failed {
                subcommand: "worktree".into(),
                stderr: "fatal: invalid reference".into(),
            })
        }
    }
    let ws = Workspace::new();
    let factory = bootstrap::ensure_factory_layout(&ws.0).unwrap();
    let manager = WorktreeManager::new(ws.0.join("repo"), factory, Failing);
    let error = manager.create("s-001", "t-001", "trunk").unwrap_err();
    assert!(
        matches!(error, OrchestratorError::Git(message) if message.contains("invalid reference"))
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn a_real_repository_gets_an_isolated_worktree_on_a_new_branch() {
    let ws = Workspace::new();
    let repo = ws.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "trunk"]);
    fs::write(repo.join("a.txt"), "a").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let factory = bootstrap::ensure_factory_layout(&ws.0).unwrap();
    let manager = WorktreeManager::new(repo.clone(), factory, SystemGit);

    let created = manager.create("s-001", "t-001", "trunk").unwrap();

    assert!(created.path.join("a.txt").exists());
    assert_eq!(
        git(&created.path, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "foundry/sprint-s-001-t-001"
    );
    assert!(matches!(
        manager.create("s-001", "t-001", "trunk"),
        Err(OrchestratorError::AlreadyExists(_))
    ));
    assert!(matches!(
        manager.create("s-001", "t-002", "no-such-ref"),
        Err(OrchestratorError::Git(_))
    ));
}

fn slot(index: u32, current: Option<&str>, status: SlotStatus) -> AgentSlot {
    AgentSlot {
        role: None,
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: format!("Dwarf {index}"),
        dwarf_role: "Mason".into(),
        tech_role: "backend".into(),
        status,
        current_task: current.map(str::to_string),
        pid: None,
        heartbeat_at: None,
        room: "forge".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "coding".into(),
        mood: "ok".into(),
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

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

async fn running() -> (TaskScheduler<FakeFoundryDb>, Repo<FakeFoundryDb>) {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(task("t-001", TaskStatus::Coding, &["src/a"], &[]))
        .await
        .unwrap();
    repo.put(task("t-002", TaskStatus::Queued, &["src/b"], &[]))
        .await
        .unwrap();
    repo.put(slot(1, Some("p-001-demo/t-001"), SlotStatus::Working))
        .await
        .unwrap();
    (
        TaskScheduler::new(repo.clone(), &FactoryConfig::default()),
        repo,
    )
}

async fn audits(repo: &Repo<FakeFoundryDb>, action: &str) -> Vec<AuditRecord> {
    let mut found: Vec<AuditRecord> = repo.list().await.unwrap();
    found.retain(|a| a.action == action);
    found
}

#[tokio::test]
async fn circuit_breaker_halts_at_three_failures() {
    let (scheduler, repo) = running().await;
    for expected in 1..MAX_RETRIES {
        let outcome = scheduler
            .fail_verification("p-001-demo/t-001")
            .await
            .unwrap();
        assert_eq!((outcome.retry_count, outcome.blocked), (expected, false));
        let stored: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
        assert_eq!(stored.status, TaskStatus::Coding);
    }
    let outcome = scheduler
        .fail_verification("p-001-demo/t-001")
        .await
        .unwrap();
    assert_eq!((outcome.retry_count, outcome.blocked), (MAX_RETRIES, true));

    let stored: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::BlockedUser);
    let freed: AgentSlot = repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(freed.current_task, None);
    assert_eq!(freed.last_task.as_deref(), Some("p-001-demo/t-001"));
    assert_eq!(freed.status, SlotStatus::IdlePub);
    let alerts = audits(&repo, "orchestrator.circuit_breaker").await;
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].subject, "p-001-demo/t-001");
    assert_eq!(alerts[0].details["retry_count"], 3);

    let again = scheduler.fail_verification("p-001-demo/t-001").await;
    assert!(matches!(again, Err(OrchestratorError::NotReady(_))));
    assert_eq!(audits(&repo, "orchestrator.circuit_breaker").await.len(), 1);
}

#[tokio::test]
async fn only_a_running_task_can_fail_verification() {
    let (scheduler, _) = running().await;
    assert!(matches!(
        scheduler.fail_verification("p-001-demo/t-002").await,
        Err(OrchestratorError::NotReady(_))
    ));
    assert!(matches!(
        scheduler.fail_verification("p-001-demo/missing").await,
        Err(OrchestratorError::NotReady(_))
    ));
}

#[tokio::test]
async fn a_user_can_release_a_task_the_breaker_blocked() {
    let (scheduler, repo) = running().await;
    for _ in 0..MAX_RETRIES {
        scheduler
            .fail_verification("p-001-demo/t-001")
            .await
            .unwrap();
    }
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    };
    assert!(matches!(
        scheduler.reset_blocked("p-001-demo/t-001", &agent).await,
        Err(OrchestratorError::UserOnlyGate { .. })
    ));
    scheduler
        .reset_blocked("p-001-demo/t-001", &user())
        .await
        .unwrap();
    let stored: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!((stored.status, stored.retry_count), (TaskStatus::Queued, 0));
    assert!(matches!(
        scheduler.reset_blocked("p-001-demo/t-002", &user()).await,
        Err(OrchestratorError::NotReady(_))
    ));
}

#[tokio::test]
async fn blocked_question_frees_worker_slot() {
    let (scheduler, repo) = running().await;

    let id = scheduler
        .escalate_question(
            "p-001-demo/t-001",
            QuestionKind::Decision,
            "Use the new API?",
            vec!["Yes".into(), "No".into()],
        )
        .await
        .unwrap();

    let blocked: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(blocked.status, TaskStatus::BlockedUser);
    let freed: AgentSlot = repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(
        (freed.current_task, freed.status),
        (None, SlotStatus::IdlePub)
    );
    let question: QuestionRecord = repo.get(&id).await.unwrap().unwrap();
    assert_eq!(question.status, QuestionStatus::Pending);
    assert_eq!(question.task.as_deref(), Some("p-001-demo/t-001"));
    assert_eq!(question.sprint.as_deref(), Some("s-001-demo"));
    assert_eq!(question.actor.kind, ActorKind::Agent);
    assert_eq!(question.options, ["Yes", "No"]);

    let tasks: Vec<TaskRecord> = repo.list().await.unwrap();
    assert_eq!(ready(&tasks, 5), ["p-001-demo/t-002"]);
}

#[tokio::test]
async fn an_answer_requeues_the_task_and_is_available_for_its_next_run() {
    let (scheduler, repo) = running().await;
    let first = scheduler
        .escalate_question("p-001-demo/t-001", QuestionKind::Decision, "A?", vec![])
        .await
        .unwrap();
    let second = scheduler
        .escalate_question(
            "p-001-demo/t-001",
            QuestionKind::ReviewAmbiguity,
            "B?",
            vec![],
        )
        .await
        .unwrap_err();
    assert!(matches!(second, OrchestratorError::NotReady(_)));

    scheduler
        .answer_question(&first, "yes", &user())
        .await
        .unwrap();

    let stored: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::Queued);
    assert_eq!(
        scheduler.answers_for("p-001-demo/t-001").await.unwrap(),
        [("A?".to_string(), "yes".to_string())]
    );
    let again = scheduler.answer_question(&first, "no", &user()).await;
    assert!(again.is_err());
    assert_eq!(
        scheduler.answers_for("p-001-demo/t-001").await.unwrap()[0].1,
        "yes"
    );
}

#[tokio::test]
async fn a_task_stays_blocked_until_all_its_questions_are_answered() {
    let (scheduler, repo) = running().await;
    let first = scheduler
        .escalate_question("p-001-demo/t-001", QuestionKind::Decision, "A?", vec![])
        .await
        .unwrap();
    let mut other: QuestionRecord = repo.get(&first).await.unwrap().unwrap();
    other.id = "second".into();
    repo.put(other).await.unwrap();

    scheduler
        .answer_question(&first, "yes", &user())
        .await
        .unwrap();
    let still: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(still.status, TaskStatus::BlockedUser);

    scheduler
        .answer_question("second", "ok", &user())
        .await
        .unwrap();
    let done: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(done.status, TaskStatus::Queued);
}

#[tokio::test]
async fn an_agent_cannot_answer_a_question() {
    let (scheduler, repo) = running().await;
    let id = scheduler
        .escalate_question("p-001-demo/t-001", QuestionKind::Decision, "A?", vec![])
        .await
        .unwrap();
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    };
    assert!(matches!(
        scheduler.answer_question(&id, "yes", &agent).await,
        Err(OrchestratorError::UserOnlyGate { .. })
    ));
    let question: QuestionRecord = repo.get(&id).await.unwrap().unwrap();
    assert_eq!(question.status, QuestionStatus::Pending);
}

#[tokio::test]
async fn the_service_schedules_within_the_configured_limit_and_reserves_the_integrator_slot() {
    let (_, repo) = running().await;
    let mut state = repo.factory_state().await.unwrap();
    state.max_workers = 1;
    repo.put(state).await.unwrap();
    let config = FactoryConfig {
        max_workers: 2,
        ..FactoryConfig::default()
    };
    let scheduler = TaskScheduler::new(repo.clone(), &config);
    assert_eq!(
        scheduler.ready("s-001-demo").await.unwrap(),
        ["p-001-demo/t-002"],
        "the stored max_workers no longer limits the scheduler"
    );

    let one = FactoryConfig {
        max_workers: 1,
        ..FactoryConfig::default()
    };
    assert!(
        TaskScheduler::new(repo.clone(), &one)
            .ready("s-001-demo")
            .await
            .unwrap()
            .is_empty()
    );

    repo.put(task("t-003", TaskStatus::PrOpen, &["src/c"], &[]))
        .await
        .unwrap();
    assert!(scheduler.ready("s-001-demo").await.unwrap().is_empty());
}

#[tokio::test]
async fn the_stored_queue_reserves_a_reviewer_while_a_request_is_in_review_and_releases_it() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    for n in 1..=4 {
        repo.put(task(
            &format!("t-00{n}"),
            TaskStatus::Queued,
            &[&format!("src/{n}")],
            &[],
        ))
        .await
        .unwrap();
    }
    repo.update::<TaskRecord>("p-001-demo/t-001", |t| t.status = TaskStatus::InReview)
        .await
        .unwrap();
    let config = FactoryConfig {
        max_workers: 3,
        ..FactoryConfig::default()
    };
    let scheduler = TaskScheduler::new(repo.clone(), &config);

    assert_eq!(
        scheduler.ready("s-001-demo").await.unwrap().len(),
        1,
        "one run in review and one reviewer reserved"
    );
    repo.update::<TaskRecord>("p-001-demo/t-001", |t| t.status = TaskStatus::MergeReady)
        .await
        .unwrap();
    assert_eq!(
        scheduler.ready("s-001-demo").await.unwrap().len(),
        3,
        "released once nothing waits for a review"
    );
}
