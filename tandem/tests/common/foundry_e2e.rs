//! The harness of the offline E2E matrix: a bare remote on local disk, an
//! in-memory store, the mock agents and forge, and a staging server on
//! 127.0.0.1. Nothing in it can reach a real remote.

use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tandem::factory::broker::git::{AllowedGitSubcommand, GitError, run_git_with_config};
use tandem::foundry::forge::Check;
use tandem::foundry::forge::mock::{ForgeCall, MockForge};
use tandem::foundry::git::worktrees::{GitRunner, SystemGit};
use tandem::foundry::git::{GitManager, HARDENED_CONFIG};
use tandem::foundry::orchestrator::delivery::{ChecksReport, Delivery, DeliveryConfig, HostChecks};
use tandem::foundry::orchestrator::supervisor::{CodingDone, Supervisor, SupervisorConfig};
use tandem::foundry::runner::events::{Finding, FindingSeverity};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::session::{RunnerConfig, WorkerRunner};
use tandem::foundry::runner::{AgentRunner, RunnerEvent};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, FoundryDb, Table, bootstrap};
use tandem::prs::{CiFailureKind, CiStatus, VcsProvider};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const DEADLINE: Duration = Duration::from_secs(30);
const RECHECK: Duration = Duration::from_millis(20);

/// Forge credentials the harness never passes on.
const FORGE_TOKENS: [&str; 6] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GLAB_TOKEN",
    "GITLAB_TOKEN",
    "SSH_AUTH_SOCK",
];

/// The environment the code under test sees: nothing of the user's.
pub fn env(_name: &str) -> Option<String> {
    None
}

/// Answers every request with 200 OK, as a healthy staging does; returns its URL.
pub fn healthy_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/health", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0; 1024];
            let _ = stream.read(&mut request);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    url
}

pub const SPRINT: &str = "s-030-demo";
pub const TASK: &str = "p-001-demo/t-001";
pub const BRANCH: &str = "foundry/sprint-s-030-demo/p-001-t-001";

/// Pushes to the test's bare remote, which is on local disk: the Foundry's own
/// runner refuses `file://` remotes.
pub struct LocalRemoteGit;

impl GitRunner for LocalRemoteGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError> {
        let config: Vec<&str> = HARDENED_CONFIG
            .iter()
            .copied()
            .filter(|setting| *setting != "protocol.file.allow=never")
            .collect();
        run_git_with_config(&config, subcommand, args, cwd, Duration::from_secs(15))
    }
}

/// Host checks that fail on the attempts listed, and record every attempt.
#[derive(Default)]
pub struct ScriptedChecks {
    pub failing: Mutex<VecDeque<bool>>,
    pub runs: Mutex<Vec<PathBuf>>,
}

impl ScriptedChecks {
    pub fn failing_first(times: usize) -> Self {
        let checks = Self::default();
        checks.failing.lock().unwrap().extend(vec![true; times]);
        checks
    }
}

impl HostChecks for ScriptedChecks {
    fn run(&self, worktree: &Path, _attempt: u32) -> ChecksReport {
        self.runs.lock().unwrap().push(worktree.to_path_buf());
        if self.failing.lock().unwrap().pop_front().unwrap_or(false) {
            ChecksReport::Failed {
                summary: "test: 1 failed (exit 101): assertion left == right".into(),
            }
        } else {
            ChecksReport::Passed {
                summary: "test: ok".into(),
            }
        }
    }
}

pub fn git(cwd: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    for token in FORGE_TOKENS {
        command.env_remove(token);
    }
    let out = command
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn slot(index: u32, tech_role: &str) -> AgentSlot {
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

pub fn task() -> TaskRecord {
    TaskRecord {
        id: TASK.into(),
        spec: Some("p-001-demo".into()),
        sprint: Some(SPRINT.into()),
        code: "t-001".into(),
        title: "Add the greeting".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec!["src/a.rs".into()],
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

pub fn completed() -> RunnerEvent {
    RunnerEvent::Completed {
        summary: "done".into(),
        files_changed: vec!["src/a.rs".into()],
    }
}

pub fn approve() -> Vec<RunnerEvent> {
    vec![RunnerEvent::ReviewResult {
        approved: true,
        findings: Vec::new(),
    }]
}

pub fn reject(comment: &str) -> Vec<RunnerEvent> {
    vec![RunnerEvent::ReviewResult {
        approved: false,
        findings: vec![Finding {
            file: "src/a.rs".into(),
            line: Some(1),
            severity: FindingSeverity::High,
            blocking: true,
            comment: comment.into(),
        }],
    }]
}

pub fn failed_ci(job: &str) -> Vec<Check> {
    vec![Check {
        id: job.into(),
        run_id: format!("run-{job}"),
        name: "test".into(),
        workflow: "ci".into(),
        status: CiStatus::Failed,
        conclusion: Some("failure".into()),
        failure: Some(CiFailureKind::CodeDefect),
        started_at: None,
        completed_at: None,
        url: String::new(),
    }]
}

pub struct Rig {
    pub root: PathBuf,
    pub repo: Repo<FakeFoundryDb>,
    pub agents: MockAgentRunner,
    pub forge: Arc<MockForge>,
    pub checks: Arc<ScriptedChecks>,
    checks_override: Option<Arc<dyn HostChecks>>,
    pub shutdown: Option<watch::Sender<bool>>,
    pub handle: Option<
        JoinHandle<Result<(), tandem::foundry::orchestrator::state_machine::OrchestratorError>>,
    >,
    pub _done: Option<mpsc::Receiver<CodingDone>>,
    pub coders: usize,
    pub workers: Option<Arc<WorkerRunner<FakeFoundryDb, MockAgentRunner>>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(shutdown) = &self.shutdown {
            let _ = shutdown.send(true);
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Rig {
    /// A workspace whose one task waits to be coded.
    pub async fn new(checks: ScriptedChecks) -> Self {
        let rig = Self::empty(checks).await;
        rig.repo.put(task()).await.unwrap();
        rig
    }

    /// A workspace with no work in it yet.
    pub async fn empty(checks: ScriptedChecks) -> Self {
        let root =
            std::env::temp_dir().join(format!("foundry-e2e-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(root.join("code")).unwrap();
        let root = root.canonicalize().unwrap();
        let code = root.join("code");
        let remote = root.join("remote.git");
        git(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "trunk",
                remote.to_str().unwrap(),
            ],
        );
        git(&code, &["init", "-q", "-b", "trunk"]);
        git(&code, &["config", "user.name", "t"]);
        git(&code, &["config", "user.email", "t@example.com"]);
        fs::write(code.join("README.md"), "demo\n").unwrap();
        git(&code, &["add", "README.md"]);
        git(&code, &["commit", "-qm", "init"]);
        git(
            &code,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&code, &["push", "-q", "origin", "trunk"]);
        bootstrap::ensure_factory_layout(&root).unwrap();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        for record in [slot(0, "orchestrator"), slot(1, "backend"), slot(3, "qa")] {
            repo.put(record).await.unwrap();
        }
        Self {
            root,
            repo: repo.clone(),
            agents: MockAgentRunner::new().recording(repo),
            forge: Arc::new(
                MockForge::new()
                    .with_provider(VcsProvider::GitHub)
                    .with_next_number(7)
                    .with_git(LocalRemoteGit),
            ),
            checks: Arc::new(checks),
            checks_override: None,
            shutdown: None,
            handle: None,
            _done: None,
            coders: 1,
            workers: None,
        }
    }

    /// Overrides the host checks runner used by this delivery rig.
    pub fn with_checks(mut self, checks: Arc<dyn HostChecks>) -> Self {
        self.checks_override = Some(checks);
        self
    }

    /// A second coder and an independent task, `t-002`, that owns `src/b.rs`.
    pub async fn with_sibling(mut self) -> Self {
        self.repo.put(slot(2, "backend")).await.unwrap();
        let mut sibling = task();
        sibling.id = "p-001-demo/t-002".into();
        sibling.code = "t-002".into();
        sibling.title = "Add the farewell".into();
        sibling.owned_paths = vec!["src/b.rs".into()];
        self.repo.put(sibling).await.unwrap();
        self.coders = 2;
        self
    }

    pub fn worktree(&self) -> PathBuf {
        self.root
            .join(".factory/worktrees/coding")
            .join(format!("{SPRINT}-p-001-t-001"))
    }

    /// A coder run that writes `text` to `src/a.rs` in the task's worktree.
    pub fn coder_writes(&self, text: &'static str) {
        let file = self.worktree().join("src/a.rs");
        self.agents.push_effect(vec![completed()], move || {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, text).unwrap();
        });
    }

    pub fn start(&mut self) {
        self.workers = Some(self.start_with(Arc::new(self.agents.clone())));
    }

    /// Starts the supervisor with `agents` as its coders and reviewers.
    pub fn start_with<R: AgentRunner + 'static>(
        &mut self,
        agents: Arc<R>,
    ) -> Arc<WorkerRunner<FakeFoundryDb, R>> {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), &self.root));
        let workers = Arc::new(WorkerRunner::new(
            self.repo.clone(),
            sync,
            self.root.join(".factory"),
            agents,
            None,
            RunnerConfig::default(),
        ));
        let git = Arc::new(GitManager::new(
            self.root.join("code"),
            self.root.join(".factory"),
            SystemGit,
        ));
        let delivery = Delivery::new(
            self.repo.clone(),
            workers.clone(),
            self.forge.clone(),
            git.clone(),
            self.checks_override
                .clone()
                .unwrap_or_else(|| self.checks.clone()),
            DeliveryConfig {
                base_branch: "trunk".into(),
                review_cycle_cap: 3,
                ci_fix_cap: 3,
                ci_poll: Duration::from_millis(10),
                ci_timeout: Duration::from_secs(10),
                tick: Duration::from_millis(10),
            },
        )
        .with_settings(self.root.join(".factory"));
        let (done_tx, done) = mpsc::channel(4);
        let supervisor = Supervisor::new(
            self.repo.clone(),
            workers.clone(),
            git,
            SupervisorConfig {
                base_branch: "trunk".into(),
                coders: self.coders,
                tick: Duration::from_millis(20),
                max_workers: 5,
                auto_assign: true,
            },
            done_tx,
        )
        .with_delivery(Arc::new(delivery));
        let (shutdown, rx) = watch::channel(false);
        let (_nudge, nudges) = mpsc::channel(1);
        self.handle = Some(tokio::spawn(supervisor.run(nudges, rx)));
        self.shutdown = Some(shutdown);
        self._done = Some(done);
        workers
    }

    /// Stops the supervisor and waits for it.
    pub async fn stop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(true);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }

    pub async fn executing(&self) {
        let mut state = self.repo.factory_state().await.unwrap();
        state.status = FactoryStatus::ExecutingSprint;
        state.current_sprint = Some(SPRINT.into());
        self.repo.put(state).await.unwrap();
    }

    pub async fn task(&self) -> TaskRecord {
        self.repo.get::<TaskRecord>(TASK).await.unwrap().unwrap()
    }

    /// Returns once `check` yields a value, looking again after every store
    /// change, and failing after [`DEADLINE`].
    pub async fn until<T>(&self, what: &str, mut check: impl AsyncFnMut(&Self) -> Option<T>) -> T {
        let mut changes = self.repo.db().watch(&Table::ALL).await.unwrap();
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(found) = check(self).await {
                return found;
            }
            if Instant::now() > deadline {
                panic!("never {what}; audit: {:?}", self.audit_actions().await);
            }
            // What the mocks record is not always a store change.
            let _ = tokio::time::timeout(RECHECK, changes.recv()).await;
        }
    }

    /// Waits for the task `id` to be in `status`, failing on another end state.
    pub async fn reaches(&self, id: &str, status: TaskStatus) -> TaskRecord {
        let what = format!("{id} reached {status:?}");
        self.until(&what, async |rig| {
            let task = rig.task_named(id).await;
            if task.status == status {
                return Some(task);
            }
            let ended = match task.status {
                TaskStatus::Failed | TaskStatus::Merged => true,
                TaskStatus::BlockedUser => status != TaskStatus::BlockedUser,
                _ => false,
            };
            if ended {
                let audit = rig.audit_actions().await;
                let details = rig.failure_details(id).await;
                panic!(
                    "{id} ended {:?}; audit: {audit:?}; details: {details}",
                    task.status
                );
            }
            None
        })
        .await
    }

    pub async fn settles(&self, status: TaskStatus) -> TaskRecord {
        self.reaches(TASK, status).await
    }

    /// Waits until the agents have been started `count` times.
    pub async fn spawned(&self, count: usize) {
        let what = format!("{count} agent runs started");
        self.until(&what, async |rig| {
            (rig.agents.requests().len() >= count).then_some(())
        })
        .await;
    }

    pub async fn task_named(&self, id: &str) -> TaskRecord {
        self.repo.get::<TaskRecord>(id).await.unwrap().unwrap()
    }

    pub async fn audit_actions(&self) -> Vec<String> {
        let mut rows: Vec<AuditRecord> = self.repo.list().await.unwrap();
        rows.sort_by(|a, b| a.at.total_cmp(&b.at));
        rows.into_iter().map(|a| a.action).collect()
    }

    pub async fn failure_details(&self, id: &str) -> String {
        let mut rows: Vec<AuditRecord> = self.repo.list().await.unwrap();
        rows.sort_by(|a, b| a.at.total_cmp(&b.at));
        let audit: Vec<String> = rows
            .into_iter()
            .filter(|a| {
                matches!(
                    a.action.as_str(),
                    "delivery.escalated"
                        | "run.outside_worktree"
                        | "run.route"
                        | "supervisor.run_failed"
                )
            })
            .map(|a| format!("{}({}): {}", a.action, a.subject, a.details))
            .collect();
        let questions: Vec<String> = self
            .repo
            .list::<QuestionRecord>()
            .await
            .unwrap()
            .into_iter()
            .filter(|q| q.task.as_deref() == Some(id))
            .map(|q| format!("{}={}", q.id, q.prompt))
            .collect();
        format!("audit={audit:?}; questions={questions:?}")
    }

    pub async fn cycles(&self) -> Vec<ReviewCycleRecord> {
        let mut cycles: Vec<ReviewCycleRecord> = self.repo.list().await.unwrap();
        cycles.sort_by_key(|c| c.round);
        cycles
    }

    pub fn pushes(&self) -> usize {
        self.forge
            .calls()
            .iter()
            .filter(|c| matches!(c, ForgeCall::Push { .. }))
            .count()
    }

    pub fn remote_file(&self) -> String {
        git(
            &self.root.join("remote.git"),
            &["show", &format!("{BRANCH}:src/a.rs")],
        )
    }

    /// After cleanup: no worktree, no Foundry branch here or on the remote, and a
    /// clean checkout.
    pub fn assert_no_leftovers(&self) {
        let code = self.root.join("code");
        assert!(git(&code, &["status", "--porcelain"]).is_empty());
        assert_eq!(git(&code, &["worktree", "list"]).lines().count(), 1);
        for repo in [code, self.root.join("remote.git")] {
            let left = git(&repo, &["branch", "--list", "foundry/*"]);
            assert!(left.is_empty(), "{}: {left}", repo.display());
        }
        for kind in ["coding", "review"] {
            let dir = self.root.join(".factory/worktrees").join(kind);
            let left: Vec<_> = fs::read_dir(dir).unwrap().collect();
            assert!(left.is_empty(), "{kind}: {left:?}");
        }
    }

    pub fn prompts(&self, role: SlotRole) -> Vec<String> {
        self.agents
            .requests()
            .into_iter()
            .filter(|r| r.role == role)
            .map(|r| r.prompt)
            .collect()
    }

    pub async fn slot(&self, index: u32) -> AgentSlot {
        self.repo
            .get::<AgentSlot>(&format!("slot-{index}"))
            .await
            .unwrap()
            .unwrap()
    }
}
