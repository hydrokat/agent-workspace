//! The supervisor dispatches ready tasks of the executing sprint to coder slots,
//! one coder at a time, each in its own coding worktree.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use tandem::foundry::config::FactoryConfig;
use tandem::foundry::git::GitManager;
use tandem::foundry::git::worktrees::SystemGit;
use tandem::foundry::orchestrator::scheduler::TaskScheduler;
use tandem::foundry::orchestrator::supervisor::{
    CodingDone, Supervisor, SupervisorConfig, claim_coder_slot,
};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::session::{RunnerConfig, WorkerRunner};
use tandem::foundry::runner::{RunStatus, RunnerEvent};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const SPRINT: &str = "s-030-demo";

struct Fixture {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    agents: MockAgentRunner,
    workers: Arc<WorkerRunner<FakeFoundryDb, MockAgentRunner>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn task(code: &str, path: &str) -> TaskRecord {
    TaskRecord {
        id: format!("p-001-demo/{code}"),
        spec: Some("p-001-demo".into()),
        sprint: Some(SPRINT.into()),
        code: code.into(),
        title: format!("Task {code}"),
        file_path: None,
        content_hash: None,
        owned_paths: vec![path.into()],
        depends_on: Vec::new(),
        verify_cmd: None,
        status: TaskStatus::Queued,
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

fn slot(index: u32, tech_role: &str) -> AgentSlot {
    AgentSlot {
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: format!("Dwarf {index}"),
        dwarf_role: "Mason".into(),
        tech_role: tech_role.into(),
        role: SlotRole::for_tech_role(tech_role),
        status: SlotStatus::IdlePub,
        current_task: None,
        pid: None,
        heartbeat_at: None,
        room: "pub".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "idle".into(),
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

async fn fixture() -> Fixture {
    let root = std::env::temp_dir().join(format!(
        "foundry-supervisor-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(root.join("code")).unwrap();
    let root = root.canonicalize().unwrap();
    let code = root.join("code");
    git(&code, &["init", "-q", "-b", "trunk"]);
    fs::write(code.join("README.md"), "demo\n").unwrap();
    git(&code, &["add", "README.md"]);
    git(&code, &["commit", "-qm", "init"]);
    let factory = bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let agents = MockAgentRunner::new().recording(repo.clone());
    let workers = Arc::new(WorkerRunner::new(
        repo.clone(),
        sync,
        factory,
        Arc::new(agents.clone()),
        None,
        RunnerConfig::default(),
    ));
    for record in [
        slot(0, "orchestrator"),
        slot(1, "backend"),
        slot(2, "frontend"),
        slot(3, "qa"),
    ] {
        repo.put(record).await.unwrap();
    }
    for record in [task("t-001", "src/a.rs"), task("t-002", "src/b.rs")] {
        repo.put(record).await.unwrap();
    }
    Fixture {
        root,
        repo,
        agents,
        workers,
    }
}

struct Running {
    shutdown: watch::Sender<bool>,
    done: mpsc::Receiver<CodingDone>,
    handle: JoinHandle<Result<(), tandem::foundry::orchestrator::state_machine::OrchestratorError>>,
}

impl Fixture {
    async fn executing(&self) {
        let mut state = self.repo.factory_state().await.unwrap();
        state.status = FactoryStatus::ExecutingSprint;
        state.current_sprint = Some(SPRINT.into());
        self.repo.put(state).await.unwrap();
    }

    fn start(&self) -> Running {
        self.start_with(1)
    }

    fn start_with(&self, coders: usize) -> Running {
        self.start_capped(coders, 5)
    }

    fn start_capped(&self, coders: usize, max_workers: u32) -> Running {
        self.start_with_options(coders, max_workers, true)
    }

    fn start_with_options(&self, coders: usize, max_workers: u32, auto_assign: bool) -> Running {
        let git = Arc::new(GitManager::new(
            self.root.join("code"),
            self.root.join(".factory"),
            SystemGit,
        ));
        let (done_tx, done) = mpsc::channel(4);
        let config = SupervisorConfig {
            base_branch: "trunk".into(),
            coders,
            tick: Duration::from_millis(20),
            max_workers,
            auto_assign,
        };
        let supervisor = Supervisor::new(
            self.repo.clone(),
            self.workers.clone(),
            git,
            config,
            done_tx,
        );
        let (shutdown, rx) = watch::channel(false);
        let (_nudge, nudges) = mpsc::channel(1);
        let handle = tokio::spawn(supervisor.run(nudges, rx));
        Running {
            shutdown,
            done,
            handle,
        }
    }

    async fn slot(&self, index: u32) -> AgentSlot {
        self.repo
            .get::<AgentSlot>(&format!("slot-{index}"))
            .await
            .unwrap()
            .unwrap()
    }

    async fn task(&self, code: &str) -> TaskRecord {
        self.repo
            .get::<TaskRecord>(&format!("p-001-demo/{code}"))
            .await
            .unwrap()
            .unwrap()
    }

    async fn until(&self, what: &str, check: impl AsyncFn(&Self) -> bool) {
        for _ in 0..250 {
            if check(self).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {what}");
    }
}

impl Running {
    async fn stop(self) {
        self.shutdown.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(10), self.handle)
            .await
            .expect("the supervisor stops")
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn nothing_is_dispatched_unless_a_sprint_is_executing() {
    let fx = fixture().await;
    fx.agents.push(vec![]);
    let running = fx.start();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(fx.agents.requests().is_empty());
    assert_eq!(fx.task("t-001").await.status, TaskStatus::Queued);

    fx.executing().await;
    fx.until("a dispatch", async |fx| !fx.agents.requests().is_empty())
        .await;
    let request = &fx.agents.requests()[0];
    let worktree = fx
        .root
        .join(".factory/worktrees/coding/s-030-demo-p-001-t-001");
    assert_eq!(request.cwd, worktree);
    assert_eq!(request.task.as_deref(), Some("p-001-demo/t-001"));
    let task = fx.task("t-001").await;
    assert_eq!(
        task.branch_name.as_deref(),
        Some("foundry/sprint-s-030-demo/p-001-t-001")
    );
    running.stop().await;
}

#[tokio::test]
async fn one_coder_runs_at_a_time_and_the_slot_comes_back() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push(vec![RunnerEvent::Completed {
        summary: "one".into(),
        files_changed: vec!["src/a.rs".into()],
    }]);
    fx.agents.push_hold(vec![]);
    let mut running = fx.start();

    let first = tokio::time::timeout(Duration::from_secs(10), running.done.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.task, "p-001-demo/t-001");
    assert_eq!(
        first.worktree.branch,
        "foundry/sprint-s-030-demo/p-001-t-001"
    );
    let outcome = first.outcome.expect("the run ended");
    assert_eq!(
        (outcome.status, outcome.summary.as_deref()),
        (RunStatus::Success, Some("one"))
    );
    let coder = fx.slot(first.slot).await;
    assert_eq!(coder.last_task.as_deref(), Some("p-001-demo/t-001"));
    assert_ne!(coder.tech_role, "orchestrator");
    assert_ne!(coder.tech_role, "qa");

    fx.until("the second dispatch", async |fx| {
        fx.agents.requests().len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fx.agents.requests().len(),
        2,
        "no third run while one is held"
    );
    let slots = fx.repo.list::<AgentSlot>().await.unwrap();
    assert_eq!(
        slots
            .iter()
            .filter(|s| s.status == SlotStatus::Working)
            .count(),
        1,
        "one coder at a time"
    );
    running.stop().await;
}

#[tokio::test]
async fn shutdown_during_a_run_checkpoints_and_stops_it() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push_hold(vec![]);
    let running = fx.start();
    fx.until("the run", async |fx| fx.agents.requests().len() == 1)
        .await;
    fx.until("a working slot", async |fx| {
        fx.repo
            .list::<AgentSlot>()
            .await
            .unwrap()
            .iter()
            .any(|s| s.status == SlotStatus::Working)
    })
    .await;

    running.stop().await;

    let run_id = fx.agents.requests()[0].run_id.clone();
    assert_eq!(fx.agents.stops(), [run_id]);
    let slots = fx.repo.list::<AgentSlot>().await.unwrap();
    assert!(
        slots.iter().all(|s| s.status != SlotStatus::Working),
        "{slots:?}"
    );
}

#[tokio::test]
async fn heartbeats_show_on_the_slot_and_usage_reaches_the_ledger() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push_hold(vec![
        RunnerEvent::Usage {
            input_tokens: 100,
            output_tokens: 20,
            cache_tokens: 5,
            cost_usd: 0.01,
        },
        RunnerEvent::Heartbeat {
            activity: "writing\u{1b}[31m tests\n for login".into(),
            file: Some("src/a.rs".into()),
        },
    ]);
    let running = fx.start();
    fx.until("a heartbeat", async |fx| {
        fx.repo
            .list::<AgentSlot>()
            .await
            .unwrap()
            .iter()
            .any(|s| s.heartbeat_at.is_some())
    })
    .await;
    let slots = fx.repo.list::<AgentSlot>().await.unwrap();
    let coder = slots.iter().find(|s| s.heartbeat_at.is_some()).unwrap();
    assert_eq!(coder.activity, "writing tests for login");

    running.stop().await;
    let ledger = fx.repo.list::<TokenLedgerRecord>().await.unwrap();
    assert!(!ledger.is_empty(), "the run's usage is in the ledger");
}

#[tokio::test]
async fn two_claims_never_get_the_same_slot() {
    let fx = fixture().await;
    let repo = fx.repo.clone();
    repo.update::<AgentSlot>("slot-2", |s| s.status = SlotStatus::Working)
        .await
        .unwrap();
    let mut state = repo.factory_state().await.unwrap();
    state.max_workers = 2;
    repo.put(state).await.unwrap();
    let (a, b) = tokio::join!(
        claim_coder_slot(&repo, "p-001-demo/t-001"),
        claim_coder_slot(&repo, "p-001-demo/t-002")
    );
    let claimed: Vec<u32> = [a.unwrap(), b.unwrap()].into_iter().flatten().collect();
    assert_eq!(claimed, [1], "one place under the limit, one claim");
    let slot = fx.slot(1).await;
    assert_eq!(slot.status, SlotStatus::Working);
    assert!(slot.current_task.is_some());
    assert_eq!(
        claim_coder_slot(&repo, "p-001-demo/t-003").await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_worktree_that_cannot_be_cut_frees_the_slot_and_fails_the_task() {
    let fx = fixture().await;
    fx.executing().await;
    git(
        &fx.root.join("code"),
        &["branch", "foundry/sprint-s-030-demo/p-001-t-001"],
    );
    fx.agents.push_hold(vec![]);
    let running = fx.start();
    fx.until("the failure", async |fx| {
        fx.task("t-001").await.status == TaskStatus::Failed
    })
    .await;

    let slots = fx.repo.list::<AgentSlot>().await.unwrap();
    assert!(
        slots
            .iter()
            .all(|s| s.current_task.as_deref() != Some("p-001-demo/t-001")),
        "{slots:?}"
    );
    let audits = fx.repo.list::<AuditRecord>().await.unwrap();
    assert!(
        audits
            .iter()
            .any(|a| a.action == "supervisor.dispatch_failed" && a.subject == "p-001-demo/t-001")
    );
    fx.until("the next task", async |fx| fx.agents.requests().len() == 1)
        .await;
    assert_eq!(
        fx.agents.requests()[0].task.as_deref(),
        Some("p-001-demo/t-002")
    );
    running.stop().await;
}

#[tokio::test]
async fn while_one_coder_runs_no_other_task_starts() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push_hold(vec![]);
    fx.agents.push_hold(vec![]);
    let running = fx.start();
    fx.until("the first run", async |fx| fx.agents.requests().len() == 1)
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fx.agents.requests().len(),
        1,
        "a second coder started while the first runs"
    );
    assert_eq!(fx.task("t-002").await.status, TaskStatus::Queued);
    running.stop().await;
}

fn decision() -> RunnerEvent {
    RunnerEvent::DecisionRequired {
        severity: QuestionSeverity::Destructive,
        prompt: "Drop the legacy users table?".into(),
        options: vec!["Keep it".into(), "Drop it".into()],
    }
}

#[tokio::test]
async fn a_decision_blocks_only_its_task_and_frees_its_slot() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push(vec![decision()]);
    fx.agents.push_hold(vec![]);
    let running = fx.start_with(2);

    fx.until("the sibling runs", async |fx| {
        fx.agents.requests().len() == 2
    })
    .await;
    fx.until("the task blocks", async |fx| {
        fx.task("t-001").await.status == TaskStatus::BlockedUser
    })
    .await;
    let slots: Vec<AgentSlot> = fx.repo.list().await.unwrap();
    assert!(
        slots
            .iter()
            .all(|s| s.current_task.as_deref() != Some("p-001-demo/t-001")),
        "the blocked task holds no slot: {slots:?}"
    );
    let sibling = slots
        .iter()
        .find(|s| s.current_task.as_deref() == Some("p-001-demo/t-002"))
        .expect("the sibling keeps its slot");
    assert_eq!(sibling.status, SlotStatus::Working);
    let questions: Vec<QuestionRecord> = fx.repo.list().await.unwrap();
    let [question] = &questions[..] else {
        panic!("{questions:?}")
    };
    assert_eq!(question.task.as_deref(), Some("p-001-demo/t-001"));
    assert_eq!(question.severity, Some(QuestionSeverity::Destructive));
    assert_eq!(question.status, QuestionStatus::Pending);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fx.agents.requests().len(),
        2,
        "the blocked task is not started again"
    );
    running.stop().await;
}

#[tokio::test]
async fn an_answer_requeues_the_task_into_its_worktree_with_the_answer() {
    let fx = fixture().await;
    fx.repo
        .update::<TaskRecord>("p-001-demo/t-002", |t| t.status = TaskStatus::Failed)
        .await
        .unwrap();
    fx.executing().await;
    fx.agents.push(vec![decision()]);
    fx.agents.push(vec![RunnerEvent::Completed {
        summary: "kept it".into(),
        files_changed: vec![],
    }]);
    let running = fx.start();
    fx.until("the task blocks", async |fx| {
        fx.task("t-001").await.status == TaskStatus::BlockedUser
    })
    .await;
    let question = fx.repo.list::<QuestionRecord>().await.unwrap().remove(0);
    let scheduler = TaskScheduler::new(fx.repo.clone(), &FactoryConfig::default());
    let user = Actor {
        kind: ActorKind::User,
        id: "me".into(),
    };
    scheduler
        .answer_question(&question.id, "Keep it", &user)
        .await
        .unwrap();

    fx.until("the task runs again", async |fx| {
        fx.agents.requests().len() == 2
    })
    .await;
    let requests = fx.agents.requests();
    assert_eq!(requests[1].cwd, requests[0].cwd, "the same worktree");
    assert!(
        requests[1].prompt.contains("Drop the legacy users table?")
            && requests[1].prompt.contains("A: Keep it"),
        "{}",
        requests[1].prompt
    );
    assert_ne!(fx.task("t-001").await.status, TaskStatus::Failed);
    let audit: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    assert!(
        audit
            .iter()
            .all(|a| a.action != "supervisor.dispatch_failed")
    );
    running.stop().await;
}

#[tokio::test]
async fn independent_tasks_run_side_by_side_but_never_past_max_workers() {
    for (max_workers, expected) in [(1, 1), (5, 2)] {
        let fx = fixture().await;
        fx.executing().await;
        fx.agents.push_hold(vec![]);
        fx.agents.push_hold(vec![]);
        let running = fx.start_capped(2, max_workers);

        fx.until("the runs start", async |fx| {
            fx.agents.requests().len() == expected
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(
            fx.agents.requests().len(),
            expected,
            "max_workers {max_workers}"
        );
        running.stop().await;
    }
}

#[tokio::test]
async fn a_paused_sprint_stops_its_coder_requeues_the_task_and_resumes() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push_hold(vec![]);
    fx.agents.push_hold(vec![]);
    let running = fx.start();
    fx.until("the coder runs", async |fx| fx.agents.requests().len() == 1)
        .await;

    fx.repo
        .update::<FactoryState>(FACTORY_STATE_ID, |s| s.paused = true)
        .await
        .unwrap();
    fx.until("the task is queued again", async |fx| {
        fx.task("t-001").await.status == TaskStatus::Queued
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fx.agents.requests().len(), 1, "nothing starts while paused");
    assert_eq!(fx.slot(1).await.current_task, None);

    fx.repo
        .update::<FactoryState>(FACTORY_STATE_ID, |s| s.paused = false)
        .await
        .unwrap();
    fx.until("the task runs again", async |fx| {
        fx.agents.requests().len() == 2
    })
    .await;
    running.stop().await;
}

#[tokio::test]
async fn with_auto_assign_off_only_orchestrator_dispatched_slots_run() {
    let fx = fixture().await;
    fx.executing().await;
    fx.agents.push_hold(vec![]);
    let running = fx.start_with_options(2, 5, false);

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        fx.agents.requests().is_empty(),
        "queued tasks must not be auto-claimed when auto_assign is false"
    );
    assert_eq!(fx.task("t-001").await.status, TaskStatus::Queued);
    assert_eq!(fx.task("t-002").await.status, TaskStatus::Queued);

    fx.repo
        .update::<AgentSlot>("slot-1", |s| {
            s.status = SlotStatus::WakingUp;
            s.current_task = Some("p-001-demo/t-002".into());
        })
        .await
        .unwrap();

    fx.until("the dispatched slot starts", async |fx| {
        fx.agents.requests().len() == 1
    })
    .await;
    assert_eq!(
        fx.agents.requests()[0].task.as_deref(),
        Some("p-001-demo/t-002")
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fx.agents.requests().len(), 1);
    assert_eq!(fx.task("t-001").await.status, TaskStatus::Queued);
    running.stop().await;
}

#[tokio::test]
async fn dispatched_slots_respect_status_coders_cap_path_overlap_and_force_despawn_requeue() {
    let fx = fixture().await;
    fx.repo
        .update::<TaskRecord>("p-001-demo/t-002", |t| {
            t.owned_paths = vec!["src/a.rs".into()];
        })
        .await
        .unwrap();
    fx.repo
        .update::<AgentSlot>("slot-1", |s| {
            s.status = SlotStatus::WakingUp;
            s.current_task = Some("p-001-demo/t-001".into());
        })
        .await
        .unwrap();
    fx.repo
        .update::<AgentSlot>("slot-2", |s| {
            s.status = SlotStatus::WakingUp;
            s.current_task = Some("p-001-demo/t-002".into());
        })
        .await
        .unwrap();
    fx.agents.push_hold(vec![]);
    let running = fx.start_with_options(2, 5, false);

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        fx.agents.requests().is_empty(),
        "must not start while factory status is idle"
    );

    fx.executing().await;
    fx.until("first dispatched slot starts", async |fx| {
        fx.agents.requests().len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fx.agents.requests().len(),
        1,
        "overlapping owned_paths must not start concurrently"
    );
    assert_eq!(fx.task("t-002").await.status, TaskStatus::Queued);

    fx.repo
        .update::<AgentSlot>("slot-1", |s| {
            s.last_task = s.current_task.take();
            s.status = SlotStatus::TerminatedQuarters;
        })
        .await
        .unwrap();
    fx.until("force-despawned coding task requeues", async |fx| {
        fx.task("t-001").await.status == TaskStatus::Queued
    })
    .await;
    running.stop().await;
}
