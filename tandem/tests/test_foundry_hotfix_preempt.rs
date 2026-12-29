use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tandem::factory::broker::git::{AllowedGitSubcommand, GitError};
use tandem::foundry::git::worktrees::{GitRunner, WorktreeManager};
use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::orchestrator::preempt::{
    ORCHESTRATOR_SLOT, PreemptConfig, Preemptor, WorkerControl,
};
use tandem::foundry::orchestrator::state_machine::{MAX_PREEMPT_DEPTH, OrchestratorError};
use tandem::foundry::orchestrator::supervisor::{claim_coder_slot, release_slot};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};

#[derive(Clone, Default)]
struct RecordingGit {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl GitRunner for RecordingGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        _cwd: &Path,
    ) -> Result<String, GitError> {
        let mut call = vec![subcommand.as_str().to_string()];
        call.extend(args.iter().map(|a| a.to_string()));
        self.calls.lock().unwrap().push(call);
        Ok(String::new())
    }
}

/// Stands in for the worker processes: records what it was asked and, when
/// `responsive`, acknowledges each checkpoint request the way a worker would.
#[derive(Clone)]
struct FakeControl {
    repo: Repo<FakeFoundryDb>,
    responsive: bool,
    checkpoints: Arc<Mutex<Vec<(u32, String)>>>,
    interrupts: Arc<Mutex<Vec<u32>>>,
}

impl FakeControl {
    fn new(repo: Repo<FakeFoundryDb>, responsive: bool) -> Self {
        Self {
            repo,
            responsive,
            checkpoints: Arc::default(),
            interrupts: Arc::default(),
        }
    }
}

impl WorkerControl for FakeControl {
    fn request_checkpoint(&self, slot: &AgentSlot, task: &str) -> Result<(), OrchestratorError> {
        self.checkpoints
            .lock()
            .unwrap()
            .push((slot.slot_index, task.to_string()));
        if self.responsive {
            let repo = self.repo.clone();
            let (from, task) = (slot.slot_index, task.to_string());
            tokio::spawn(async move {
                let ack = AgentMessageRecord {
                    id: format!("ack-{from}"),
                    from_slot: Some(from),
                    to_slot: ORCHESTRATOR_SLOT,
                    sprint: None,
                    task: Some(task.clone()),
                    kind: MessageKind::StatusNote,
                    payload: json!({"checkpoint": task}),
                    status: MessageStatus::Unread,
                    created_at: repo.now(),
                };
                repo.send_message(ack).await.unwrap();
            });
        }
        Ok(())
    }

    fn interrupt(&self, slot: &AgentSlot) -> Result<(), OrchestratorError> {
        self.interrupts.lock().unwrap().push(slot.slot_index);
        Ok(())
    }
}

struct Fixture {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    preemptor: Preemptor<FakeFoundryDb, RecordingGit, FakeControl>,
    git: RecordingGit,
    control: FakeControl,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn config() -> PreemptConfig {
    PreemptConfig {
        checkpoint_timeout: Duration::from_millis(150),
        poll_interval: Duration::from_millis(10),
    }
}

fn fixture(responsive: bool) -> Fixture {
    let root = std::env::temp_dir().join(format!("foundry-preempt-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let factory = bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let orchestrator = Arc::new(Orchestrator::new(repo.clone(), sync));
    let git = RecordingGit::default();
    let worktrees = Arc::new(WorktreeManager::new(
        root.join("repo"),
        factory,
        git.clone(),
    ));
    let control = FakeControl::new(repo.clone(), responsive);
    let preemptor = Preemptor::new(
        orchestrator,
        repo.clone(),
        worktrees,
        control.clone(),
        config(),
    );
    Fixture {
        root,
        repo,
        preemptor,
        git,
        control,
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "orchestrator".into(),
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    }
}

fn task(code: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: format!("p-001-demo/{code}"),
        spec: Some("p-001-demo".into()),
        sprint: Some("s-001-demo".into()),
        code: code.into(),
        title: code.into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![format!("src/{code}")],
        depends_on: vec![],
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 0,
        progress_pct: 0.0,
        worktree_path: Some(format!("/work/{code}")),
        branch_name: Some(format!("foundry/sprint-s-001-demo-{code}")),
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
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
        pid: Some(100 + index),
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

async fn executing(fx: &Fixture) {
    let mut state = fx.repo.factory_state().await.unwrap();
    state.status = FactoryStatus::ExecutingSprint;
    state.current_spec = Some("p-001-demo".into());
    state.current_sprint = Some("s-001-demo".into());
    fx.repo.put(state).await.unwrap();
    for (code, status) in [
        ("t-001", TaskStatus::Coding),
        ("t-002", TaskStatus::Coding),
        ("t-003", TaskStatus::Queued),
        ("t-004", TaskStatus::Merged),
    ] {
        fx.repo.put(task(code, status)).await.unwrap();
    }
    fx.repo
        .put(slot(1, Some("p-001-demo/t-001"), SlotStatus::Working))
        .await
        .unwrap();
    fx.repo
        .put(slot(2, Some("p-001-demo/t-002"), SlotStatus::Working))
        .await
        .unwrap();
    fx.repo
        .put(slot(3, None, SlotStatus::IdlePub))
        .await
        .unwrap();
}

async fn audits(repo: &Repo<FakeFoundryDb>, action: &str) -> Vec<AuditRecord> {
    let mut found: Vec<AuditRecord> = repo.list().await.unwrap();
    found.retain(|a| a.action == action);
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

#[tokio::test]
async fn a_hotfix_pauses_the_workers_and_pushes_the_interrupted_sprint() {
    let fx = fixture(true);
    executing(&fx).await;

    let started = fx
        .preemptor
        .trigger_hotfix(user(), "Fix the login crash", "trunk")
        .await
        .unwrap();

    assert!(
        started.id.starts_with("hf-") && started.id.len() == 11,
        "{}",
        started.id
    );
    assert_eq!(
        started.paused_tasks,
        ["p-001-demo/t-001", "p-001-demo/t-002"]
    );
    assert!(started.interrupted.is_empty());
    assert_eq!(
        *fx.control.checkpoints.lock().unwrap(),
        [
            (1, "p-001-demo/t-001".to_string()),
            (2, "p-001-demo/t-002".to_string())
        ]
    );
    assert!(fx.control.interrupts.lock().unwrap().is_empty());

    let state = fx.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::HotfixPreempt);
    assert_eq!(state.current_sprint.as_deref(), Some(started.id.as_str()));
    assert_eq!(state.current_spec, None);
    assert_eq!(state.preempt_stack.len(), 1);
    let frame = &state.preempt_stack[0];
    assert_eq!(frame.sprint_id.as_deref(), Some("s-001-demo"));
    assert_eq!(frame.spec_id.as_deref(), Some("p-001-demo"));
    assert_eq!(frame.paused_tasks, started.paused_tasks);
    assert_eq!(frame.phase, Some(FactoryStatus::ExecutingSprint));
    assert_eq!(frame.hotfix_id.as_deref(), Some(started.id.as_str()));
    assert!(frame.paused_at > 0.0);

    for code in ["t-001", "t-002"] {
        let paused: TaskRecord = fx
            .repo
            .get(&format!("p-001-demo/{code}"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.status, TaskStatus::Queued);
        assert_eq!(
            paused.worktree_path.as_deref(),
            Some(&*format!("/work/{code}"))
        );
    }
    let untouched: TaskRecord = fx.repo.get("p-001-demo/t-004").await.unwrap().unwrap();
    assert_eq!(untouched.status, TaskStatus::Merged);
    for index in [1, 2] {
        let paused: AgentSlot = fx
            .repo
            .get(&format!("slot-{index}"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.status, SlotStatus::PausedHotfix);
        assert_eq!(paused.current_task, None);
        assert_eq!(
            paused.last_task.as_deref(),
            Some(&*format!("p-001-demo/t-00{index}"))
        );
    }
    let idle: AgentSlot = fx.repo.get("slot-3").await.unwrap().unwrap();
    assert_eq!(idle.status, SlotStatus::IdlePub);

    let sprint: SprintRecord = fx.repo.get(&started.id).await.unwrap().unwrap();
    assert!(sprint.is_hotfix);
    let worktree = fx.git.calls.lock().unwrap().clone();
    assert_eq!(worktree.len(), 1);
    assert_eq!(
        &worktree[0][..4],
        [
            "worktree",
            "add",
            "-b",
            &format!("foundry/hotfix-{}", started.id)
        ]
    );
    assert_eq!(worktree[0][4], "--");
    assert_eq!(worktree[0][6], "trunk");
    assert!(worktree[0][5].ends_with(&format!("wt-hotfix-{}", started.id)));
    assert_eq!(
        started.worktree.branch,
        format!("foundry/hotfix-{}", started.id)
    );
}

#[tokio::test]
async fn checkpoint_timeout_falls_back_to_interrupt() {
    let fx = fixture(false);
    executing(&fx).await;

    let began = Instant::now();
    let started = fx
        .preemptor
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(began.elapsed() >= Duration::from_millis(150));
    assert_eq!(
        started.interrupted,
        ["p-001-demo/t-001", "p-001-demo/t-002"]
    );
    assert_eq!(*fx.control.interrupts.lock().unwrap(), [1, 2]);
    let state = fx.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::HotfixPreempt);
    assert_eq!(state.preempt_stack[0].paused_tasks.len(), 2);
}

#[tokio::test]
async fn only_the_workers_that_do_not_answer_are_interrupted() {
    let fx = fixture(true);
    executing(&fx).await;
    fx.repo
        .put(slot(2, Some("p-001-demo/t-002"), SlotStatus::Working))
        .await
        .unwrap();
    struct HalfControl(FakeControl);
    impl WorkerControl for HalfControl {
        fn request_checkpoint(
            &self,
            slot: &AgentSlot,
            task: &str,
        ) -> Result<(), OrchestratorError> {
            if slot.slot_index == 1 {
                self.0.request_checkpoint(slot, task)
            } else {
                Ok(())
            }
        }
        fn interrupt(&self, slot: &AgentSlot) -> Result<(), OrchestratorError> {
            self.0.interrupt(slot)
        }
    }
    let factory = bootstrap::ensure_factory_layout(&fx.root).unwrap();
    let sync = Arc::new(MarkdownSync::new(fx.repo.clone(), &fx.root));
    let preemptor = Preemptor::new(
        Arc::new(Orchestrator::new(fx.repo.clone(), sync)),
        fx.repo.clone(),
        Arc::new(WorktreeManager::new(
            fx.root.join("repo"),
            factory,
            fx.git.clone(),
        )),
        HalfControl(fx.control.clone()),
        config(),
    );

    let started = preemptor
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    assert_eq!(started.interrupted, ["p-001-demo/t-002"]);
    assert_eq!(*fx.control.interrupts.lock().unwrap(), [2]);
}

#[tokio::test]
async fn agent_cannot_preempt_sprint() {
    let fx = fixture(true);
    executing(&fx).await;

    for actor in [agent(), system()] {
        let error = fx
            .preemptor
            .trigger_hotfix(actor, "Fix it", "trunk")
            .await
            .unwrap_err();
        assert!(
            matches!(error, OrchestratorError::UserOnlyGate { .. }),
            "{error:?}"
        );
    }

    assert!(fx.control.checkpoints.lock().unwrap().is_empty());
    assert!(fx.git.calls.lock().unwrap().is_empty());
    let state = fx.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert!(state.preempt_stack.is_empty());
    let running: TaskRecord = fx.repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(running.status, TaskStatus::Coding);
    assert_eq!(audits(&fx.repo, "orchestrator.refused").await.len(), 2);
}

#[tokio::test]
async fn preempt_stack_depth_capped() {
    let fx = fixture(true);
    executing(&fx).await;
    let mut state = fx.repo.factory_state().await.unwrap();
    state.status = FactoryStatus::HotfixPreempt;
    for n in 0..MAX_PREEMPT_DEPTH {
        state.preempt_stack.push(PreemptFrame {
            sprint_id: Some(format!("s-00{n}")),
            spec_id: None,
            paused_tasks: vec![],
            paused_at: 1.0,
            phase: Some(FactoryStatus::ExecutingSprint),
            hotfix_id: None,
            checkpoints: Vec::new(),
        });
    }
    fx.repo.put(state).await.unwrap();

    let error = fx
        .preemptor
        .trigger_hotfix(user(), "One too many", "trunk")
        .await
        .unwrap_err();

    assert_eq!(
        error,
        OrchestratorError::PreemptStackFull(MAX_PREEMPT_DEPTH)
    );
    assert!(fx.control.checkpoints.lock().unwrap().is_empty());
    assert!(fx.git.calls.lock().unwrap().is_empty());
    let state = fx.repo.factory_state().await.unwrap();
    assert_eq!(state.preempt_stack.len(), MAX_PREEMPT_DEPTH);
}

#[tokio::test]
async fn a_bad_description_or_base_branch_is_refused_before_anything_is_paused() {
    let fx = fixture(true);
    executing(&fx).await;
    let long = "x".repeat(501);
    for description in ["", "   ", "two\nlines", "bell\u{7}", &long] {
        let error = fx
            .preemptor
            .trigger_hotfix(user(), description, "trunk")
            .await
            .unwrap_err();
        assert!(
            matches!(error, OrchestratorError::PreconditionFailed(_)),
            "{description:?}"
        );
    }
    for base in ["--upload-pack=x", "a b", "../x", "", "a;b"] {
        let error = fx
            .preemptor
            .trigger_hotfix(user(), "Fix it", base)
            .await
            .unwrap_err();
        assert!(matches!(error, OrchestratorError::InvalidId(_)), "{base:?}");
    }
    assert!(fx.control.checkpoints.lock().unwrap().is_empty());
    assert!(fx.git.calls.lock().unwrap().is_empty());
    assert_eq!(
        fx.repo.factory_state().await.unwrap().status,
        FactoryStatus::ExecutingSprint
    );
}

#[tokio::test]
async fn a_finished_hotfix_resumes_the_sprint_it_interrupted() {
    let fx = fixture(true);
    executing(&fx).await;
    let started = fx
        .preemptor
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    let resumed = fx
        .preemptor
        .resume_from_preempt_stack(system())
        .await
        .unwrap();

    assert_eq!(resumed.status, FactoryStatus::ExecutingSprint);
    assert_eq!(resumed.current_sprint.as_deref(), Some("s-001-demo"));
    assert_eq!(resumed.current_spec.as_deref(), Some("p-001-demo"));
    assert!(resumed.preempt_stack.is_empty());
    assert_eq!(fx.repo.factory_state().await.unwrap(), resumed);

    let paused: TaskRecord = fx.repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(paused.status, TaskStatus::Queued);
    assert_eq!(paused.worktree_path.as_deref(), Some("/work/t-001"));
    let freed: AgentSlot = fx.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(freed.status, SlotStatus::IdlePub);
    assert_eq!(freed.last_task.as_deref(), Some("p-001-demo/t-001"));
    let sprint: SprintRecord = fx.repo.get(&started.id).await.unwrap().unwrap();
    assert!(sprint.is_hotfix);

    let again = fx.preemptor.resume_from_preempt_stack(system()).await;
    assert!(matches!(again, Err(OrchestratorError::NotReady(_))));
}

#[tokio::test]
async fn an_agent_cannot_resume_the_interrupted_sprint() {
    let fx = fixture(true);
    executing(&fx).await;
    fx.preemptor
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    let error = fx
        .preemptor
        .resume_from_preempt_stack(agent())
        .await
        .unwrap_err();

    assert!(matches!(error, OrchestratorError::ActorNotAllowed { .. }));
    let state = fx.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::HotfixPreempt);
    assert_eq!(state.preempt_stack.len(), 1);
}

#[tokio::test]
async fn a_hotfix_during_plan_review_resumes_plan_review() {
    let fx = fixture(true);
    let mut state = fx.repo.factory_state().await.unwrap();
    state.status = FactoryStatus::PlanReview;
    state.current_spec = Some("p-001-demo".into());
    fx.repo.put(state).await.unwrap();

    let started = fx
        .preemptor
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();
    assert!(started.paused_tasks.is_empty());
    assert!(fx.control.checkpoints.lock().unwrap().is_empty());

    let resumed = fx
        .preemptor
        .resume_from_preempt_stack(user())
        .await
        .unwrap();
    assert_eq!(resumed.status, FactoryStatus::PlanReview);
    assert_eq!(resumed.current_spec.as_deref(), Some("p-001-demo"));
    assert_eq!(resumed.current_sprint, None);
}

#[tokio::test]
async fn nested_hotfixes_unwind_one_frame_at_a_time() {
    let fx = fixture(true);
    executing(&fx).await;
    let first = fx
        .preemptor
        .trigger_hotfix(user(), "First", "trunk")
        .await
        .unwrap();
    let second = fx
        .preemptor
        .trigger_hotfix(user(), "Second", "trunk")
        .await
        .unwrap();
    assert_ne!(first.id, second.id);
    let state = fx.repo.factory_state().await.unwrap();
    assert_eq!(state.preempt_stack.len(), 2);
    assert_eq!(
        state.preempt_stack[1].phase,
        Some(FactoryStatus::HotfixPreempt)
    );
    assert_eq!(
        state.preempt_stack[1].sprint_id.as_deref(),
        Some(first.id.as_str())
    );

    let back = fx
        .preemptor
        .resume_from_preempt_stack(system())
        .await
        .unwrap();
    assert_eq!(back.status, FactoryStatus::HotfixPreempt);
    assert_eq!(back.current_sprint.as_deref(), Some(first.id.as_str()));
    assert_eq!(back.preempt_stack.len(), 1);

    let done = fx
        .preemptor
        .resume_from_preempt_stack(system())
        .await
        .unwrap();
    assert_eq!(done.status, FactoryStatus::ExecutingSprint);
    assert_eq!(done.current_sprint.as_deref(), Some("s-001-demo"));
    assert!(done.preempt_stack.is_empty());
}

#[tokio::test]
async fn hotfix_preempt_audited() {
    let fx = fixture(true);
    executing(&fx).await;
    let started = fx
        .preemptor
        .trigger_hotfix(user(), "Fix the login crash", "trunk")
        .await
        .unwrap();
    fx.preemptor
        .resume_from_preempt_stack(system())
        .await
        .unwrap();

    let transitions = audits(&fx.repo, "orchestrator.transition").await;
    assert_eq!(transitions.len(), 2);
    assert_eq!(transitions[0].actor, user());
    assert_eq!(transitions[0].details["effect"], "preempt");
    assert_eq!(transitions[0].details["to"], "HOTFIX_PREEMPT");
    assert_eq!(
        transitions[0].details["correlation_id"],
        started.id.as_str()
    );
    assert_eq!(transitions[1].actor, system());
    assert_eq!(transitions[1].details["effect"], "resume");
    assert_eq!(transitions[1].details["to"], "EXECUTING_SPRINT");
    assert!(transitions.iter().all(|t| t.at > 0.0));

    let begun = audits(&fx.repo, "orchestrator.hotfix_started").await;
    assert_eq!(begun.len(), 1);
    assert_eq!(begun[0].subject, started.id);
    assert_eq!(begun[0].details["description"], "Fix the login crash");
    assert_eq!(
        begun[0].details["paused_tasks"].as_array().unwrap().len(),
        2
    );
    let resumed = audits(&fx.repo, "orchestrator.hotfix_resumed").await;
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].details["sprint"], "s-001-demo");
}

#[tokio::test]
async fn a_slot_taken_by_a_hotfix_takes_the_hotfix_s_work() {
    let fx = fixture(true);
    executing(&fx).await;
    let task = "hf-test/t-001";
    assert_eq!(claim_coder_slot(&fx.repo, task).await.unwrap(), Some(3));
    release_slot(&fx.repo, 3, task).await.unwrap();

    fx.preemptor
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    for expected in [1, 2, 3] {
        let claimed = claim_coder_slot(&fx.repo, &format!("t-{expected}"))
            .await
            .unwrap();
        assert_eq!(claimed, Some(expected));
    }
}

#[tokio::test]
async fn the_interrupted_sprint_is_paused_until_the_hotfix_is_done() {
    let fx = fixture(true);
    executing(&fx).await;
    let sprint = SprintRecord {
        id: "s-001-demo".into(),
        file_path: String::new(),
        content_hash: String::new(),
        status: "open".into(),
        progress_pct: 0.0,
        is_hotfix: false,
        staging_url: None,
        synced_at: 0.0,
    };
    fx.repo.put(sprint).await.unwrap();

    let started = fx
        .preemptor
        .trigger_hotfix(user(), "Fix the login crash", "trunk")
        .await
        .unwrap();

    let sprint = async || {
        fx.repo
            .get::<SprintRecord>("s-001-demo")
            .await
            .unwrap()
            .unwrap()
            .status
    };
    assert_eq!(sprint().await, "paused");
    let task: TaskRecord = fx
        .repo
        .get(&format!("{}/t-001", started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.title, "Fix the login crash");
    assert_eq!(task.sprint.as_deref(), Some(started.id.as_str()));
    assert_eq!(task.status, TaskStatus::Queued);
    assert_eq!(task.branch_name.as_deref(), Some(&*started.worktree.branch));

    fx.preemptor
        .resume_from_preempt_stack(system())
        .await
        .unwrap();

    assert_eq!(sprint().await, "open");
    assert_eq!(
        fx.repo.factory_state().await.unwrap().rebase_due,
        started.paused_tasks
    );
}
