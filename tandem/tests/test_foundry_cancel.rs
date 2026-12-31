//! `/cancel-sprint` ends a running or stuck sprint: it stops the agents, queues what
//! was unfinished and keeps branches, worktrees and requests. Only the user can.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use tandem::foundry::git::GitManager;
use tandem::foundry::git::worktrees::SystemGit;
use tandem::foundry::orchestrator::cancel::{cancel_sprint, preview};
use tandem::foundry::orchestrator::recovery::Recovery;
use tandem::foundry::orchestrator::state_machine::{OrchestratorError, TransitionCommand};
use tandem::foundry::orchestrator::supervisor::{Supervisor, SupervisorConfig};
use tandem::foundry::orchestrator::{Orchestrator, TransitionRequest};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::session::{RunnerConfig, WorkerRunner};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const SPRINT: &str = "s-002-demo";
const WAIT: Duration = Duration::from_secs(10);

struct Fixture {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    agents: MockAgentRunner,
    workers: Arc<WorkerRunner<FakeFoundryDb, MockAgentRunner>>,
    orchestrator: Orchestrator<FakeFoundryDb>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn actor(kind: ActorKind) -> Actor {
    Actor {
        kind,
        id: "someone".into(),
    }
}

fn user() -> Actor {
    actor(ActorKind::User)
}

fn task(code: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: format!("p-001-demo/{code}"),
        spec: Some("p-001-demo".into()),
        sprint: Some(SPRINT.into()),
        code: code.into(),
        title: format!("Task {code}"),
        file_path: None,
        content_hash: None,
        owned_paths: vec![format!("src/{code}.rs")],
        depends_on: Vec::new(),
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

fn request(number: u64, task: &str) -> PullRequestRecord {
    PullRequestRecord {
        id: format!("pr-{number}"),
        task: Some(format!("p-001-demo/{task}")),
        provider: VcsProvider::Github,
        pr_number: number,
        url: format!("https://github.com/o/r/pull/{number}"),
        head_branch: format!("foundry/{task}"),
        head_sha: "a".repeat(40),
        ci_status: "PASSED".into(),
        review_status: "PENDING".into(),
        staging_status: "PENDING".into(),
        state: PrState::Open,
        review_rounds: 0,
        open_review_issues: None,
        waiting_ci_since: None,
        title: None,
        author: None,
        repo_id: None,
        room_id: None,
        merge_set: None,
        merge_order: None,
        additions: 0,
        deletions: 0,
        diff_preview: None,
    }
}

fn question(id: &str, task: &str) -> QuestionRecord {
    QuestionRecord {
        id: id.into(),
        sprint: Some(SPRINT.into()),
        task: Some(format!("p-001-demo/{task}")),
        kind: QuestionKind::Decision,
        prompt: "Which one?".into(),
        options: Vec::new(),
        answer: None,
        kb_checked_paths: Vec::new(),
        kb_vagueness_reason: None,
        status: QuestionStatus::Pending,
        actor: actor(ActorKind::System),
        severity: None,
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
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
    let root =
        std::env::temp_dir().join(format!("foundry-cancel-{}", uuid::Uuid::new_v4().simple()));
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
        sync.clone(),
        factory,
        Arc::new(agents.clone()),
        None,
        RunnerConfig::default(),
    ));
    for record in [slot(0, "orchestrator"), slot(1, "backend"), slot(2, "qa")] {
        repo.put(record).await.unwrap();
    }
    let orchestrator = Orchestrator::new(repo.clone(), sync);
    Fixture {
        root,
        repo,
        agents,
        workers,
        orchestrator,
    }
}

struct Running {
    shutdown: watch::Sender<bool>,
    handle: JoinHandle<Result<(), OrchestratorError>>,
}

impl Running {
    async fn stop(self) {
        self.shutdown.send(true).unwrap();
        tokio::time::timeout(WAIT, self.handle)
            .await
            .expect("the supervisor stops")
            .unwrap()
            .unwrap();
    }
}

impl Fixture {
    async fn phase(&self, status: FactoryStatus, paused: bool) {
        let mut state = self.repo.factory_state().await.unwrap();
        state.status = status;
        state.paused = paused;
        state.current_sprint = Some(SPRINT.into());
        state.current_spec = Some("p-001-demo".into());
        self.repo.put(state).await.unwrap();
    }

    async fn state(&self) -> FactoryState {
        self.repo.factory_state().await.unwrap()
    }

    async fn status(&self, code: &str) -> TaskStatus {
        let id = format!("p-001-demo/{code}");
        let task = self.repo.get::<TaskRecord>(&id).await.unwrap().unwrap();
        task.status
    }

    async fn cancel(&self, by: Actor) -> Result<(), OrchestratorError> {
        cancel_sprint(&self.orchestrator, &self.repo, &self.workers, by, WAIT)
            .await
            .map(|_| ())
    }

    fn supervise(&self) -> Running {
        let git = Arc::new(GitManager::new(
            self.root.join("code"),
            self.root.join(".factory"),
            SystemGit,
        ));
        let (done, mut finished) = mpsc::channel(4);
        tokio::spawn(async move { while finished.recv().await.is_some() {} });
        let config = SupervisorConfig {
            base_branch: "trunk".into(),
            coders: 1,
            tick: Duration::from_millis(20),
            max_workers: 3,
            auto_assign: true,
        };
        let supervisor =
            Supervisor::new(self.repo.clone(), self.workers.clone(), git, config, done);
        let (shutdown, rx) = watch::channel(false);
        let (_nudge, nudges) = mpsc::channel(1);
        Running {
            shutdown,
            handle: tokio::spawn(supervisor.run(nudges, rx)),
        }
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

#[tokio::test]
async fn a_sprint_can_be_cancelled_from_every_phase_that_runs_one() {
    for (phase, paused) in [
        (FactoryStatus::ExecutingSprint, false),
        (FactoryStatus::ExecutingSprint, true),
        (FactoryStatus::Verifying, false),
        (FactoryStatus::Cleanup, false),
    ] {
        let fx = fixture().await;
        fx.phase(phase, paused).await;

        fx.cancel(user()).await.unwrap();

        let state = fx.state().await;
        assert_eq!(state.status, FactoryStatus::Idle, "{phase:?}");
        assert!(!state.paused, "{phase:?}");
        assert_eq!(state.current_sprint, None, "{phase:?}");
        assert_eq!(state.current_spec, None, "{phase:?}");
    }
}

#[tokio::test]
async fn it_stops_the_agents_and_keeps_the_work() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Queued))
        .await
        .unwrap();
    for (code, status) in [
        ("t-002", TaskStatus::MergeReady),
        ("t-003", TaskStatus::BlockedUser),
        ("t-004", TaskStatus::Merged),
    ] {
        fx.repo.put(task(code, status)).await.unwrap();
    }
    fx.repo.put(request(5, "t-002")).await.unwrap();
    fx.repo.put(question("q-1", "t-003")).await.unwrap();
    let mut elsewhere = task("t-009", TaskStatus::BlockedUser);
    elsewhere.sprint = Some("s-001-other".into());
    fx.repo.put(elsewhere).await.unwrap();
    let mut theirs = question("q-9", "t-009");
    theirs.sprint = Some("s-001-other".into());
    fx.repo.put(theirs).await.unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;
    fx.agents.push_hold(vec![]);
    let running = fx.supervise();
    fx.until("an agent", async |fx| fx.agents.requests().len() == 1)
        .await;
    let worktree = fx.agents.requests()[0].cwd.clone();

    let planned = preview(&fx.repo).await.unwrap();
    assert_eq!(
        (
            planned.agents,
            planned.requeued,
            planned.requests.as_slice()
        ),
        (1, 2, ["PR #5".to_string()].as_slice())
    );
    fx.cancel(user()).await.unwrap();

    assert!(!fx.agents.stops().is_empty(), "the agent was told to stop");
    assert_eq!(fx.status("t-001").await, TaskStatus::Queued);
    assert_eq!(fx.status("t-002").await, TaskStatus::MergeReady);
    assert_eq!(fx.status("t-003").await, TaskStatus::Queued);
    assert_eq!(fx.status("t-004").await, TaskStatus::Merged);
    let asked: QuestionRecord = fx.repo.get("q-1").await.unwrap().unwrap();
    assert_eq!(asked.status, QuestionStatus::Dismissed);
    assert_eq!(fx.status("t-009").await, TaskStatus::BlockedUser);
    let theirs: QuestionRecord = fx.repo.get("q-9").await.unwrap().unwrap();
    assert_eq!(theirs.status, QuestionStatus::Pending, "another sprint's");
    let open: PullRequestRecord = fx.repo.get("pr-5").await.unwrap().unwrap();
    assert_eq!(open.state, PrState::Open);
    assert!(worktree.is_dir(), "the worktree is kept");
    let branches = git(&fx.root.join("code"), &["branch", "--list", "foundry/*"]);
    assert!(branches.contains("p-001-t-001"), "{branches}");
    let slots: Vec<AgentSlot> = fx.repo.list().await.unwrap();
    assert!(slots.iter().all(|s| s.current_task.is_none()), "{slots:?}");

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fx.agents.requests().len(), 1, "nothing starts again");
    let audits: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    let cancelled = audits.iter().find(|a| a.action == "sprint.cancelled");
    assert!(
        cancelled.is_some_and(|a| a.actor.kind == ActorKind::User
            && a.details.to_string().contains("p-001-demo/t-001")),
        "{cancelled:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn only_statuses_that_need_no_agent_are_kept_with_a_request() {
    use TaskStatus::*;
    for (status, left) in [
        (PrOpen, Queued),
        (InReview, Queued),
        (Remediating, Queued),
        (WaitingCi, Queued),
        (MergeReady, MergeReady),
        (Failed, Failed),
    ] {
        let fx = fixture().await;
        fx.repo.put(task("t-001", status)).await.unwrap();
        fx.repo.put(request(5, "t-001")).await.unwrap();
        fx.phase(FactoryStatus::ExecutingSprint, false).await;

        fx.cancel(user()).await.unwrap();

        assert_eq!(fx.status("t-001").await, left, "{status:?}");
    }
}

#[tokio::test]
async fn agents_of_a_sprint_ended_elsewhere_are_stopped() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Queued))
        .await
        .unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;
    fx.agents.push_hold(vec![]);
    let running = fx.supervise();
    fx.until("an agent", async |fx| fx.agents.requests().len() == 1)
        .await;

    // What another dashboard's /cancel-sprint leaves: the slots are freed too.
    for mut slot in fx.repo.list::<AgentSlot>().await.unwrap() {
        slot.current_task = None;
        fx.repo.put(slot).await.unwrap();
    }
    let mut state = fx.state().await;
    state.status = FactoryStatus::Idle;
    state.current_sprint = None;
    fx.repo.put(state).await.unwrap();

    fx.until("the agent stopped", async |fx| {
        !fx.agents.stops().is_empty()
    })
    .await;
    fx.until("the task queued", async |fx| {
        fx.status("t-001").await == TaskStatus::Queued
    })
    .await;
    running.stop().await;
}

#[tokio::test]
async fn only_the_user_cancels() {
    for kind in [ActorKind::Agent, ActorKind::System] {
        let fx = fixture().await;
        fx.phase(FactoryStatus::ExecutingSprint, false).await;

        let refused = fx.cancel(actor(kind)).await.unwrap_err();

        assert!(
            matches!(refused, OrchestratorError::UserOnlyGate { .. }),
            "{refused:?}"
        );
        let state = fx.state().await;
        assert_eq!(state.status, FactoryStatus::ExecutingSprint);
        assert!(!state.paused, "a refusal stops nothing");
        let audits: Vec<AuditRecord> = fx.repo.list().await.unwrap();
        assert!(
            audits
                .iter()
                .any(|a| a.details.to_string().contains("CancelSprint")),
            "{audits:?}"
        );
    }
}

#[tokio::test]
async fn a_hotfix_is_finished_first_and_an_idle_foundry_has_nothing_to_cancel() {
    let fx = fixture().await;
    fx.phase(FactoryStatus::HotfixPreempt, false).await;
    let refused = fx.cancel(user()).await.unwrap_err().to_string();
    assert!(refused.contains("hotfix"), "{refused}");
    assert_eq!(fx.state().await.status, FactoryStatus::HotfixPreempt);

    let idle = fixture().await;
    let refused = idle.cancel(user()).await.unwrap_err();
    assert!(
        matches!(refused, OrchestratorError::IllegalTransition { .. }),
        "{refused:?}"
    );
}

#[tokio::test]
async fn agents_that_do_not_stop_in_time_leave_the_sprint_paused() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Coding))
        .await
        .unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;
    // A supervisor that has not let go of its run.
    *fx.workers.dispatching.lock().await = 1;

    let refused = cancel_sprint(
        &fx.orchestrator,
        &fx.repo,
        &fx.workers,
        user(),
        Duration::from_millis(200),
    )
    .await
    .unwrap_err()
    .to_string();

    assert!(refused.contains("paused"), "{refused}");
    let state = fx.state().await;
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert!(state.paused);
    assert_eq!(fx.status("t-001").await, TaskStatus::Coding);
}

#[tokio::test]
async fn a_cancel_cut_off_halfway_is_finished_by_running_it_again() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Coding))
        .await
        .unwrap();
    fx.repo
        .put(task("t-003", TaskStatus::BlockedUser))
        .await
        .unwrap();
    fx.repo.put(question("q-1", "t-003")).await.unwrap();
    // What a cancel leaves when the dashboard dies before its last write.
    fx.phase(FactoryStatus::ExecutingSprint, true).await;
    let git = Arc::new(GitManager::new(
        fx.root.join("code"),
        fx.root.join(".factory"),
        SystemGit,
    ));
    Recovery::new(fx.repo.clone(), git).run().await.unwrap();

    fx.cancel(user()).await.unwrap();

    assert_eq!(fx.state().await.status, FactoryStatus::Idle);
    assert_eq!(fx.status("t-001").await, TaskStatus::Queued);
    assert_eq!(fx.status("t-003").await, TaskStatus::Queued);
}

#[tokio::test]
async fn the_same_spec_can_be_planned_again() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Coding))
        .await
        .unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;
    fx.cancel(user()).await.unwrap();

    let planning = fx
        .orchestrator
        .apply(TransitionRequest {
            command: TransitionCommand::ReadyForPlanning {
                spec: "p-001-demo".into(),
            },
            actor: user(),
            correlation_id: None,
        })
        .await
        .unwrap();

    assert_eq!(planning.status, FactoryStatus::Planning);
    let left: TaskRecord = fx.repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(
        left.sprint.as_deref(),
        Some(SPRINT),
        "/build reuses the sprint"
    );
}

#[tokio::test]
async fn the_command_asks_first_and_then_says_what_was_kept() {
    let fx = fixture().await;
    let mut coding = task("t-001", TaskStatus::Coding);
    coding.branch_name = Some("foundry/sprint-s-002-demo/p-001-t-001".into());
    fx.repo.put(coding).await.unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;
    let sync = Arc::new(MarkdownSync::new(fx.repo.clone(), &fx.root));
    let executor = Executor::with_agents(
        fx.repo.clone(),
        sync,
        fx.root.clone(),
        Arc::new(fx.agents.clone()),
    )
    .with_env(Arc::new(|_| None))
    .with_pane_role(Arc::new(|_| None));

    let asked = executor
        .execute(Action::CancelSprint { confirmed: false })
        .await;

    let [Reply::ConfirmCancel { sprint, lines }] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(sprint, SPRINT);
    let asked = lines.join(" ");
    assert!(asked.contains("1 task returns to the queue"), "{asked}");
    assert!(asked.contains("Kept: 1 branch"), "{asked}");
    assert_eq!(fx.state().await.status, FactoryStatus::ExecutingSprint);

    let done = executor
        .execute(Action::CancelSprint { confirmed: true })
        .await;

    let [Reply::Said(said)] = done.as_slice() else {
        panic!("{done:?}");
    };
    assert!(said.contains("s-002-demo is cancelled"), "{said}");
    assert!(
        said.contains("foundry/sprint-s-002-demo/p-001-t-001"),
        "{said}"
    );
    assert!(said.contains("/plan p-001-demo, then /build"), "{said}");
    assert_eq!(fx.state().await.status, FactoryStatus::Idle);
}

#[tokio::test]
async fn an_agent_terminal_cannot_cancel_and_the_try_is_recorded() {
    let fx = fixture().await;
    fx.phase(FactoryStatus::ExecutingSprint, false).await;
    let sync = Arc::new(MarkdownSync::new(fx.repo.clone(), &fx.root));
    let executor = Executor::with_agents(
        fx.repo.clone(),
        sync,
        fx.root.clone(),
        Arc::new(fx.agents.clone()),
    )
    .with_env(Arc::new(|name| {
        (name == "TANDEM_ROLE").then(|| "worker".to_string())
    }))
    .with_pane_role(Arc::new(|_| None));

    let refused = executor
        .execute(Action::CancelSprint { confirmed: true })
        .await;

    assert!(
        matches!(refused.as_slice(), [Reply::Failed(_)]),
        "{refused:?}"
    );
    let state = fx.state().await;
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert!(!state.paused);
    let audits: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    assert!(
        audits.iter().any(|a| a.action == "sprint.cancel_denied"),
        "{audits:?}"
    );
}

/// The task's file, as the planner writes it, saying `status`.
fn task_file(code: &str, status: &str) -> String {
    format!(
        "# {code}: Task {code}\n\n## Objectives\n- [ ] do it\n\n## Affected Paths\n- `src/{code}.rs`\n\n\
         ## Depends On\n- None\n\n## Status\n- [ ] {status}\n"
    )
}

#[tokio::test]
async fn task_files_left_in_progress_or_blocked_do_not_undo_the_queueing() {
    let fx = fixture().await;
    let dir = fx.root.join("specs/p-001-demo");
    fs::create_dir_all(&dir).unwrap();
    let plan = "# Implementation Plan: Demo\n\n## Tasks\n\
                - [ ] t-001: [New Feature] Task t-001\n\
                - [ ] t-002: [New Feature] Task t-002\n";
    fs::write(dir.join("impl.md"), plan).unwrap();
    for code in ["t-001", "t-002"] {
        fs::write(dir.join(format!("{code}.md")), task_file(code, "Pending")).unwrap();
    }
    let sync = MarkdownSync::new(fx.repo.clone(), &fx.root);
    sync.sync_all().await.unwrap();
    for (code, status) in [
        ("t-001", TaskStatus::Coding),
        ("t-002", TaskStatus::BlockedUser),
    ] {
        let id = format!("p-001-demo/{code}");
        let mut task: TaskRecord = fx.repo.get(&id).await.unwrap().unwrap();
        task.sprint = Some(SPRINT.into());
        task.status = status;
        fx.repo.put(task).await.unwrap();
    }
    // What the workers reported through their files since the last sync.
    fs::write(dir.join("t-001.md"), task_file("t-001", "In Progress")).unwrap();
    fs::write(dir.join("t-002.md"), task_file("t-002", "Blocked")).unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;

    fx.cancel(user()).await.unwrap();
    // `/plan` and `/build` both read the files again.
    sync.sync_all().await.unwrap();

    assert_eq!(fx.status("t-001").await, TaskStatus::Queued);
    assert_eq!(fx.status("t-002").await, TaskStatus::Queued);
}

#[tokio::test]
async fn the_gates_of_a_cancelled_sprint_ask_again() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Merged))
        .await
        .unwrap();
    let gate = |id: &str, status: QuestionStatus| {
        let mut q = question(id, "t-001");
        q.task = None;
        q.status = status;
        q
    };
    let deploy = format!("question-deploy-{SPRINT}-1");
    let cleanup = format!("question-cleanup-{SPRINT}");
    let other_cleanup = "question-cleanup-s-001-old";
    for q in [
        gate(&deploy, QuestionStatus::Answered),
        gate(&cleanup, QuestionStatus::Pending),
        gate(other_cleanup, QuestionStatus::Pending),
        gate("question-probe-asked", QuestionStatus::Pending),
        gate("question-probe-refused", QuestionStatus::Answered),
    ] {
        let mut q = q;
        if q.id == other_cleanup {
            q.sprint = Some("s-001-old".into());
        }
        fx.repo.put(q).await.unwrap();
    }
    fx.phase(FactoryStatus::Verifying, false).await;

    fx.cancel(user()).await.unwrap();

    for gone in [&deploy[..], &cleanup, "question-probe-asked"] {
        let left: Option<QuestionRecord> = fx.repo.get(gone).await.unwrap();
        assert_eq!(left, None, "{gone}");
    }
    for (kept, status) in [
        (other_cleanup, QuestionStatus::Pending),
        ("question-probe-refused", QuestionStatus::Answered),
    ] {
        let left: QuestionRecord = fx.repo.get(kept).await.unwrap().unwrap();
        assert_eq!(left.status, status, "{kept}");
    }
}

#[tokio::test]
async fn a_deploy_check_cut_off_by_a_cancel_is_not_picked_up_again() {
    let fx = fixture().await;
    fx.repo
        .put(task("t-001", TaskStatus::Merged))
        .await
        .unwrap();
    let run = |id: &str, sprint: &str, finished_at| DeployRunRecord {
        id: id.into(),
        sprint: sprint.into(),
        status: DeployStatus::Deploying,
        workflow: Some("deploy.yml".into()),
        external_run_id: None,
        health_url: None,
        http_status: None,
        version: None,
        error_log: None,
        started_at: 1.0,
        finished_at,
    };
    for record in [
        run("waiting", SPRINT, None),
        run("done", SPRINT, Some(2.0)),
        run("other", "s-001-old", None),
    ] {
        fx.repo.put(record).await.unwrap();
    }
    fx.phase(FactoryStatus::Verifying, false).await;

    fx.cancel(user()).await.unwrap();

    let mut left: Vec<String> = fx
        .repo
        .list::<DeployRunRecord>()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    left.sort();
    assert_eq!(left, ["done", "other"]);
}

#[tokio::test]
async fn a_task_the_sync_moves_to_a_later_sprint_is_still_held_and_queued() {
    let fx = fixture().await;
    let dir = fx.root.join("specs/p-001-demo");
    fs::create_dir_all(&dir).unwrap();
    let plan = "# Implementation Plan: Demo\n\n## Tasks\n\
                - [ ] t-001: [New Feature] Task t-001\n\
                - [ ] t-002: [New Feature] Task t-002\n";
    fs::write(dir.join("impl.md"), plan).unwrap();
    for code in ["t-001", "t-002"] {
        fs::write(dir.join(format!("{code}.md")), task_file(code, "Pending")).unwrap();
    }
    let sync = MarkdownSync::new(fx.repo.clone(), &fx.root);
    sync.sync_all().await.unwrap();
    for (code, status) in [
        ("t-001", TaskStatus::MergeReady),
        ("t-002", TaskStatus::Coding),
    ] {
        let id = format!("p-001-demo/{code}");
        let mut task: TaskRecord = fx.repo.get(&id).await.unwrap().unwrap();
        task.sprint = Some(SPRINT.into());
        task.status = status;
        fx.repo.put(task).await.unwrap();
    }
    fx.repo.put(request(5, "t-001")).await.unwrap();
    fx.repo
        .put(question("question-hold", "t-001"))
        .await
        .unwrap();
    // The spec is added to a sprint planned for later while this one runs.
    let later = fx.root.join("sprints/s-003-next");
    fs::create_dir_all(&later).unwrap();
    let sprint = "# Sprint s-003: Next\n\n## Metadata\n- **Sprint**: s-003-next\n\
                  - **Status**: planned\n\n## Prioritized Scope (MoSCoW & RICE)\n\n\
                  | Phase | Title |\n|---|---|\n| p-001-demo | Demo |\n";
    fs::write(later.join("sprint.md"), sprint).unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;

    fx.cancel(user()).await.unwrap();

    let moved: TaskRecord = fx.repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(moved.sprint.as_deref(), Some("s-003-next"), "it moved");
    assert_eq!(moved.status, TaskStatus::MergeReady);
    assert_eq!(fx.status("t-002").await, TaskStatus::Queued);
    let audit: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    let held = audit
        .iter()
        .any(|a| a.action == "auto-merge.kept" && a.subject == "pr-5");
    assert!(held, "auto-merge leaves its request to the user");
}

#[tokio::test]
async fn a_question_of_a_task_moved_before_the_cancel_stays_open() {
    let fx = fixture().await;
    let mut moved = task("t-001", TaskStatus::MergeReady);
    moved.sprint = Some("s-003-next".into());
    fx.repo.put(moved).await.unwrap();
    fx.repo
        .put(question("question-hold", "t-001"))
        .await
        .unwrap();
    let mut own = question("question-own", "t-001");
    own.task = None;
    fx.repo.put(own).await.unwrap();
    fx.phase(FactoryStatus::ExecutingSprint, false).await;

    fx.cancel(user()).await.unwrap();

    for (id, status) in [
        ("question-hold", QuestionStatus::Pending),
        ("question-own", QuestionStatus::Dismissed),
    ] {
        let left: QuestionRecord = fx.repo.get(id).await.unwrap().unwrap();
        assert_eq!(left.status, status, "{id}");
    }
}
