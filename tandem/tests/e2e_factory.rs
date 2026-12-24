//! The delivery loop end to end, offline: the supervisor starts a coder on a ready
//! task, and the loop runs the host checks, pushes to a real bare remote, opens a
//! request on `MockForge`, has it reviewed and waits for CI, until the request is
//! ready for the user's `/merge`. It never merges.
#![cfg(unix)]

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tandem::factory::broker::git::{AllowedGitSubcommand, GitError, run_git_with_config};
use tandem::foundry::forge::mock::{ForgeCall, MockForge};
use tandem::foundry::forge::{Check, ReviewVerdict as PostedVerdict};
use tandem::foundry::git::worktrees::{GitRunner, SystemGit, WorktreeManager};
use tandem::foundry::git::{GitManager, HARDENED_CONFIG};
use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::orchestrator::cleanup::{Cleaner, CleanupRequest, CleanupTarget};
use tandem::foundry::orchestrator::delivery::{ChecksReport, Delivery, DeliveryConfig, HostChecks};
use tandem::foundry::orchestrator::preempt::{PreemptConfig, Preemptor};
use tandem::foundry::orchestrator::recovery::Recovery;
use tandem::foundry::orchestrator::supervisor::{CodingDone, Supervisor, SupervisorConfig};
use tandem::foundry::orchestrator::verify::{Verified, VerifyGate};
use tandem::foundry::runner::RunnerEvent;
use tandem::foundry::runner::events::{Finding, FindingSeverity};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::session::{RunnerConfig, WorkerRunner};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};
use tandem::prs::{CiFailureKind, CiStatus, VcsProvider};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const SPRINT: &str = "s-030-demo";
const TASK: &str = "p-001-demo/t-001";
const BRANCH: &str = "foundry/sprint-s-030-demo/p-001-t-001";

/// Pushes to the test's bare remote, which is on local disk: the Foundry's own
/// runner refuses `file://` remotes.
struct LocalRemoteGit;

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
struct ScriptedChecks {
    failing: Mutex<VecDeque<bool>>,
    runs: Mutex<Vec<PathBuf>>,
}

impl ScriptedChecks {
    fn failing_first(times: usize) -> Self {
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

fn git(cwd: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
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
    }
}

fn task() -> TaskRecord {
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
    }
}

fn completed() -> RunnerEvent {
    RunnerEvent::Completed {
        summary: "done".into(),
        files_changed: vec!["src/a.rs".into()],
    }
}

fn approve() -> Vec<RunnerEvent> {
    vec![RunnerEvent::ReviewResult {
        approved: true,
        findings: Vec::new(),
    }]
}

fn reject(comment: &str) -> Vec<RunnerEvent> {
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

fn failed_ci(job: &str) -> Vec<Check> {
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

struct Rig {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    agents: MockAgentRunner,
    forge: Arc<MockForge>,
    checks: Arc<ScriptedChecks>,
    shutdown: Option<watch::Sender<bool>>,
    handle: Option<
        JoinHandle<Result<(), tandem::foundry::orchestrator::state_machine::OrchestratorError>>,
    >,
    _done: Option<mpsc::Receiver<CodingDone>>,
    coders: usize,
    workers: Option<Arc<WorkerRunner<FakeFoundryDb, MockAgentRunner>>>,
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
    async fn new(checks: ScriptedChecks) -> Self {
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
        repo.put(task()).await.unwrap();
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
            shutdown: None,
            handle: None,
            _done: None,
            coders: 1,
            workers: None,
        }
    }

    /// A second coder and an independent task, `t-002`, that owns `src/b.rs`.
    async fn with_sibling(mut self) -> Self {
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

    fn worktree(&self) -> PathBuf {
        self.root
            .join(".factory/worktrees/coding")
            .join(format!("{SPRINT}-p-001-t-001"))
    }

    /// A coder run that writes `text` to `src/a.rs` in the task's worktree.
    fn coder_writes(&self, text: &'static str) {
        let file = self.worktree().join("src/a.rs");
        self.agents.push_effect(vec![completed()], move || {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, text).unwrap();
        });
    }

    fn start(&mut self) {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), &self.root));
        let workers = Arc::new(WorkerRunner::new(
            self.repo.clone(),
            sync,
            self.root.join(".factory"),
            Arc::new(self.agents.clone()),
            None,
            RunnerConfig::default(),
        ));
        self.workers = Some(workers.clone());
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
            self.checks.clone(),
            DeliveryConfig {
                base_branch: "trunk".into(),
                review_cycle_cap: 3,
                ci_fix_cap: 3,
                ci_poll: Duration::from_millis(10),
                ci_timeout: Duration::from_secs(10),
                tick: Duration::from_millis(10),
            },
        );
        let (done_tx, done) = mpsc::channel(4);
        let supervisor = Supervisor::new(
            self.repo.clone(),
            workers,
            git,
            SupervisorConfig {
                base_branch: "trunk".into(),
                coders: self.coders,
                tick: Duration::from_millis(20),
                max_workers: 5,
            },
            done_tx,
        )
        .with_delivery(Arc::new(delivery));
        let (shutdown, rx) = watch::channel(false);
        let (_nudge, nudges) = mpsc::channel(1);
        self.handle = Some(tokio::spawn(supervisor.run(nudges, rx)));
        self.shutdown = Some(shutdown);
        self._done = Some(done);
    }

    async fn executing(&self) {
        let mut state = self.repo.factory_state().await.unwrap();
        state.status = FactoryStatus::ExecutingSprint;
        state.current_sprint = Some(SPRINT.into());
        self.repo.put(state).await.unwrap();
    }

    async fn task(&self) -> TaskRecord {
        self.repo.get::<TaskRecord>(TASK).await.unwrap().unwrap()
    }

    /// Waits for the task to settle in `status`, failing on any other end state.
    async fn settles(&self, status: TaskStatus) -> TaskRecord {
        for _ in 0..1500 {
            let task = self.task().await;
            if task.status == status {
                return task;
            }
            assert!(
                !matches!(task.status, TaskStatus::Failed | TaskStatus::Merged)
                    && (status == TaskStatus::BlockedUser
                        || task.status != TaskStatus::BlockedUser),
                "task ended {:?} waiting for {status:?}; audit: {:?}",
                task.status,
                self.audit_actions().await
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "task never reached {status:?}: {:?}; audit: {:?}",
            self.task().await.status,
            self.audit_actions().await
        );
    }

    async fn audit_actions(&self) -> Vec<String> {
        let mut rows: Vec<AuditRecord> = self.repo.list().await.unwrap();
        rows.sort_by(|a, b| a.at.total_cmp(&b.at));
        rows.into_iter().map(|a| a.action).collect()
    }

    async fn cycles(&self) -> Vec<ReviewCycleRecord> {
        let mut cycles: Vec<ReviewCycleRecord> = self.repo.list().await.unwrap();
        cycles.sort_by_key(|c| c.round);
        cycles
    }

    fn pushes(&self) -> usize {
        self.forge
            .calls()
            .iter()
            .filter(|c| matches!(c, ForgeCall::Push { .. }))
            .count()
    }

    fn remote_file(&self) -> String {
        git(
            &self.root.join("remote.git"),
            &["show", &format!("{BRANCH}:src/a.rs")],
        )
    }

    fn prompts(&self, role: SlotRole) -> Vec<String> {
        self.agents
            .requests()
            .into_iter()
            .filter(|r| r.role == role)
            .map(|r| r.prompt)
            .collect()
    }

    async fn slot(&self, index: u32) -> AgentSlot {
        self.repo
            .get::<AgentSlot>(&format!("slot-{index}"))
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn e2e_happy_path_stops_at_merge_ready_without_merging() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    let task = rig.settles(TaskStatus::MergeReady).await;
    assert_eq!(task.branch_name.as_deref(), Some(BRANCH));
    assert_eq!(rig.remote_file(), "pub fn hello() {}");
    assert_eq!(
        rig.checks.runs.lock().unwrap().len(),
        1,
        "checks run before the push"
    );

    let calls = rig.forge.calls();
    let created = calls
        .iter()
        .find_map(|c| match c {
            ForgeCall::CreatePr {
                head,
                base,
                title,
                draft,
                ..
            } => Some((head.clone(), base.clone(), title.clone(), *draft)),
            _ => None,
        })
        .expect("a request was opened");
    assert_eq!(created.0, BRANCH);
    assert_eq!(created.1, "trunk");
    assert!(created.2.contains("Add the greeting"), "{}", created.2);
    assert!(!created.3, "not a draft");
    assert!(rig.forge.merge_calls().is_empty(), "the loop never merges");

    let pulls: Vec<PullRequestRecord> = rig.repo.list().await.unwrap();
    let [pull] = &pulls[..] else {
        panic!("one request record: {pulls:?}")
    };
    assert_eq!(pull.task.as_deref(), Some(TASK));
    assert_eq!(pull.pr_number, 7);
    assert_eq!(pull.state, PrState::Open);
    assert_eq!(pull.review_status, "APPROVED");
    assert_eq!(pull.ci_status, "PASSED");
    let head = git(&rig.root.join("remote.git"), &["rev-parse", BRANCH]);
    assert_eq!(pull.head_sha, head, "approved and green at the pushed head");

    let cycles = rig.cycles().await;
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].verdict, ReviewVerdict::Pass);
    assert_eq!(cycles[0].head_sha, head);
    assert_eq!(cycles[0].reviewer_slot, Some(3));

    let cards: Vec<AgentMessageRecord> = rig.repo.list().await.unwrap();
    let card = cards
        .iter()
        .find(|m| m.kind == MessageKind::PrReady)
        .expect("a ready to merge card");
    assert_eq!(card.to_slot, 0);
    let text = card.payload["text"].as_str().unwrap();
    assert!(text.contains("/merge"), "{text}");
    assert!(text.contains("#7"), "{text}");

    let reviewer = &rig.prompts(SlotRole::Reviewer)[0];
    assert!(
        reviewer.contains("#7") && reviewer.contains(&head),
        "{reviewer}"
    );
    for index in [1, 3] {
        let slot = rig.slot(index).await;
        assert_eq!(slot.status, SlotStatus::IdlePub, "slot {index} is free");
        assert_eq!(slot.current_task, None);
    }

    let audit = rig.audit_actions().await;
    let audited_pushes = audit.iter().filter(|a| *a == "forge.push_branch").count();
    assert_eq!(
        audited_pushes,
        rig.pushes(),
        "every push is audited: {audit:?}"
    );
    assert!(
        audit.iter().any(|a| a == "delivery.merge_ready"),
        "{audit:?}"
    );
}

#[tokio::test]
async fn e2e_review_remediation_loop() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("pub fn hello() { todo!() }\n");
    rig.agents.push(reject("hello must not panic"));
    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let cycles = rig.cycles().await;
    let verdicts: Vec<_> = cycles
        .iter()
        .map(|c| (c.round, c.verdict, c.blocking_issues))
        .collect();
    assert_eq!(
        verdicts,
        [
            (1, ReviewVerdict::ChangesRequested, 1),
            (2, ReviewVerdict::Pass, 0)
        ]
    );
    assert_ne!(
        cycles[0].head_sha, cycles[1].head_sha,
        "the fix was reviewed"
    );

    let posted: Vec<String> = rig
        .forge
        .calls()
        .iter()
        .filter_map(|c| match c {
            ForgeCall::Review { pr: 7, body } => Some(body.clone()),
            _ => None,
        })
        .collect();
    let [comment] = &posted[..] else {
        panic!("the findings are posted once: {posted:?}")
    };
    assert!(
        comment.contains(PostedVerdict::RequestChanges.heading()),
        "{comment}"
    );
    assert!(comment.contains("hello must not panic"), "{comment}");
    assert!(comment.contains("src/a.rs:1"), "{comment}");

    let coders = rig.prompts(SlotRole::Coder);
    assert_eq!(coders.len(), 2);
    assert!(coders[1].contains("hello must not panic"), "{}", coders[1]);
    assert_eq!(rig.pushes(), 2, "pushed again after the fix");
    assert_eq!(rig.remote_file(), "pub fn hello() {}");
    assert_eq!(rig.task().await.review_rounds, 2);

    let audit = rig.audit_actions().await;
    let audited = audit.iter().filter(|a| *a == "forge.post_review").count();
    assert_eq!(audited, 1, "the comment is audited: {audit:?}");
    assert!(rig.forge.merge_calls().is_empty());
}

#[tokio::test]
async fn e2e_ci_failure_auto_fix() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.forge.queue_ci(failed_ci("job-1"));
    rig.forge.set_log(
        "job-1",
        "thread 'greets' panicked at src/a.rs:1: expected hello\n",
    );
    rig.coder_writes("pub fn hello() -> u8 { 0 }\n");
    rig.agents.push(approve());
    rig.coder_writes("pub fn hello() -> u8 { 1 }\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let coders = rig.prompts(SlotRole::Coder);
    assert_eq!(coders.len(), 2);
    assert!(
        coders[1].contains("expected hello"),
        "the log goes to the coder: {}",
        coders[1]
    );
    assert_eq!(rig.pushes(), 2);
    assert_eq!(rig.remote_file(), "pub fn hello() -> u8 { 1 }");

    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .remove(0);
    let cycles = rig.cycles().await;
    assert_eq!(
        cycles.last().unwrap().head_sha,
        pull.head_sha,
        "the fixed head was reviewed again"
    );
    assert_eq!(pull.ci_status, "PASSED");
    assert_eq!(rig.task().await.retry_count, 1);
    assert!(rig.forge.merge_calls().is_empty());
}

#[tokio::test]
async fn e2e_fourth_ci_failure_escalates_to_the_user() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    for job in ["job-1", "job-2", "job-3", "job-4"] {
        rig.forge.queue_ci(failed_ci(job));
        rig.forge.set_log(job, &format!("{job}: still red\n"));
    }
    rig.coder_writes("v1\n");
    rig.agents.push(approve());
    for text in ["v2\n", "v3\n", "v4\n"] {
        rig.coder_writes(text);
        rig.agents.push(approve());
    }
    rig.executing().await;
    rig.start();

    let task = rig.settles(TaskStatus::BlockedUser).await;
    assert_eq!(task.retry_count, 3, "three fixes, then the breaker");
    assert_eq!(rig.prompts(SlotRole::Coder).len(), 4, "no fifth coder run");

    let questions: Vec<QuestionRecord> = rig.repo.list().await.unwrap();
    let [question] = &questions[..] else {
        panic!("one question: {questions:?}")
    };
    assert_eq!(question.severity, Some(QuestionSeverity::Escalated));
    assert_eq!(question.task.as_deref(), Some(TASK));
    assert_eq!(question.status, QuestionStatus::Pending);
    assert!(
        question.prompt.contains("job-4: still red"),
        "{}",
        question.prompt
    );

    let coder = rig.slot(1).await;
    assert_eq!(coder.status, SlotStatus::IdlePub, "the slot is released");
    assert_eq!(coder.current_task, None);
    assert!(rig.forge.merge_calls().is_empty());
    assert!(
        rig.audit_actions()
            .await
            .iter()
            .any(|a| a == "delivery.escalated")
    );
}

#[tokio::test]
async fn a_failing_host_check_goes_back_to_the_coder_before_any_push() {
    let mut rig = Rig::new(ScriptedChecks::failing_first(1)).await;
    rig.coder_writes("broken\n");
    rig.coder_writes("fixed\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    assert_eq!(rig.checks.runs.lock().unwrap().len(), 2);
    assert_eq!(rig.pushes(), 1, "the failing tree was never pushed");
    assert_eq!(rig.remote_file(), "fixed");
    let coders = rig.prompts(SlotRole::Coder);
    assert!(
        coders[1].contains("assertion left == right"),
        "{}",
        coders[1]
    );
}

#[tokio::test]
async fn a_review_result_from_the_coder_is_ignored() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    let file = rig.worktree().join("src/a.rs");
    rig.agents.push_effect(
        vec![
            RunnerEvent::ReviewResult {
                approved: true,
                findings: Vec::new(),
            },
            completed(),
        ],
        move || {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "self-approved\n").unwrap();
        },
    );
    rig.agents.push(reject("not reviewed yet"));
    rig.coder_writes("reviewed\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let verdicts: Vec<_> = rig.cycles().await.iter().map(|c| c.verdict).collect();
    assert_eq!(
        verdicts,
        [ReviewVerdict::ChangesRequested, ReviewVerdict::Pass],
        "only the reviewer's verdicts count"
    );
}

#[tokio::test]
async fn a_review_of_a_head_that_moved_is_not_recorded() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("mine\n");
    let forge = rig.forge.clone();
    rig.agents.push_effect(approve(), move || {
        forge.move_head(7, &"e".repeat(40));
    });
    rig.executing().await;
    rig.start();

    let task = rig.settles(TaskStatus::BlockedUser).await;
    assert_eq!(task.status, TaskStatus::BlockedUser);
    assert!(
        rig.cycles().await.is_empty(),
        "the stale verdict is dropped"
    );
    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .remove(0);
    assert_ne!(pull.review_status, "APPROVED");
    let audit = rig.audit_actions().await;
    assert!(
        audit.iter().any(|a| a == "delivery.review_stale"),
        "{audit:?}"
    );
    assert!(rig.forge.merge_calls().is_empty());
}

#[test]
fn nothing_in_the_loop_can_merge() {
    for (name, source) in [
        (
            "delivery.rs",
            include_str!("../src/foundry/orchestrator/delivery.rs"),
        ),
        (
            "supervisor.rs",
            include_str!("../src/foundry/orchestrator/supervisor.rs"),
        ),
    ] {
        for door in [
            "merge_pr",
            "execute_auto_merge",
            "try_auto_merge",
            "merge_for_user",
            "gated_merge",
        ] {
            assert!(!source.contains(door), "{name} reaches {door}");
        }
    }
    let integrator = include_str!("../src/foundry/orchestrator/integrator.rs");
    assert!(!integrator.contains("try_auto_merge"));
}

#[tokio::test]
async fn e2e_crash_recovery_and_cleanup() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.agents.push_hold(Vec::new());
    rig.executing().await;
    rig.start();
    rig.settles(TaskStatus::Coding).await;
    fs::create_dir_all(rig.worktree().join("src")).unwrap();
    fs::write(rig.worktree().join("src/a.rs"), "pub fn half() {}\n").unwrap();
    let git_manager = GitManager::new(rig.root.join("code"), rig.root.join(".factory"), SystemGit);
    let trunk = git(&rig.root.join("code"), &["rev-parse", "trunk"]);
    let stray_review = git_manager.review(99, trunk.trim()).unwrap();
    let mut reused = Command::new("sleep").arg("30").spawn().unwrap();

    rig.handle.take().unwrap().abort();
    rig.shutdown.take();
    rig.repo
        .put(WorkerRunRecord {
            id: "run-crashed".into(),
            task: TASK.into(),
            sprint: Some(SPRINT.into()),
            runner_type: RunnerType::LocalWorktree,
            external_run_id: None,
            status: "STARTED".into(),
            tokens_used: 0,
            cost_usd: 0.0,
            log_path: None,
            failure_kind: None,
        })
        .await
        .unwrap();
    rig.repo
        .update::<AgentSlot>("slot-1", |s| s.pid = Some(reused.id()))
        .await
        .unwrap();

    let report = Recovery::new(rig.repo.clone(), Arc::new(git_manager))
        .run()
        .await
        .unwrap();

    assert!(
        report.slots_cleared.contains(&"slot-1".to_string()),
        "{report:?}"
    );
    let slot: AgentSlot = rig.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!((slot.pid, slot.current_task.as_deref()), (None, None));
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert!(
        reused.try_wait().unwrap().is_none(),
        "a reused PID is never signalled"
    );
    reused.kill().unwrap();
    let _ = reused.wait();
    assert_eq!(
        report.runs_closed,
        [("run-crashed".to_string(), "PREEMPTED".to_string())]
    );
    assert_eq!(
        report.worktrees_removed,
        std::slice::from_ref(&stray_review)
    );
    assert!(!stray_review.exists());
    let task = rig.task().await;
    assert_eq!(task.status, TaskStatus::Queued);
    assert!(rig.worktree().is_dir(), "the task keeps its worktree");
    assert!(
        git(&rig.worktree(), &["status", "--porcelain"])
            .trim()
            .is_empty(),
        "the half-done work is checkpointed"
    );

    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.start();
    rig.settles(TaskStatus::MergeReady).await;
    rig.shutdown.take().map(|s| s.send(true));
    if let Some(handle) = rig.handle.take() {
        let _ = handle.await;
    }
    assert_eq!(rig.remote_file(), "pub fn hello() {}");
    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .remove(0);
    rig.repo
        .update::<PullRequestRecord>(&pull.id, |p| p.state = PrState::Merged)
        .await
        .unwrap();
    rig.repo
        .update::<TaskRecord>(TASK, |t| t.status = TaskStatus::Merged)
        .await
        .unwrap();

    let sync = Arc::new(MarkdownSync::new(rig.repo.clone(), &rig.root));
    let orchestrator = Arc::new(Orchestrator::new(rig.repo.clone(), sync.clone()));
    let gate = VerifyGate::new(
        rig.repo.clone(),
        orchestrator.clone(),
        sync,
        rig.root.clone(),
        rig.root.join("code"),
        None,
    );
    assert_eq!(gate.tick().await.unwrap(), Verified::Skipped);
    let (cleaned, state) = Cleaner::new(
        orchestrator,
        rig.repo.clone(),
        LocalRemoteGit,
        rig.root.join("code"),
        rig.root.join(".factory"),
        Arc::new(|| 2_000_000_000.0),
    )
    .with_base_branch("trunk".into())
    .cleanup(CleanupRequest {
        target: CleanupTarget::Sprint(SPRINT.into()),
        actor: Actor {
            kind: ActorKind::System,
            id: "orchestrator".into(),
        },
        waive_gates: false,
        current_job_started_at: None,
    })
    .await
    .unwrap();

    assert_eq!(state.status, FactoryStatus::Idle);
    assert_eq!(cleaned.local_branches_deleted, [BRANCH]);
    assert_eq!(
        cleaned.remote_branches_deleted.first().map(String::as_str),
        Some(BRANCH)
    );
    let code = rig.root.join("code");
    assert!(git(&code, &["status", "--porcelain"]).trim().is_empty());
    assert!(
        git(&code, &["branch", "--list", "foundry/*"])
            .trim()
            .is_empty()
    );
    assert!(git(&code, &["branch", "--list", "trunk"]).contains("trunk"));
    let remote = rig.root.join("remote.git");
    assert!(
        git(&remote, &["branch", "--list", "foundry/*"])
            .trim()
            .is_empty()
    );
    for kind in ["coding", "review"] {
        let left: Vec<_> = fs::read_dir(rig.root.join(".factory/worktrees").join(kind))
            .unwrap()
            .collect();
        assert!(left.is_empty(), "{kind}: {left:?}");
    }
    let actions = rig.audit_actions().await;
    for action in [
        "recovery.slot_cleared",
        "recovery.run_closed",
        "recovery.worktree_removed",
        "recovery.task_requeued",
        "orchestrator.cleanup",
    ] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
}

#[tokio::test]
async fn e2e_non_blocking_user_decision() {
    let mut rig = Rig::new(ScriptedChecks::default())
        .await
        .with_sibling()
        .await;
    rig.agents.push(vec![RunnerEvent::DecisionRequired {
        severity: tandem::foundry::store::models::QuestionSeverity::Destructive,
        prompt: "Drop the legacy greeting table?".into(),
        options: vec!["Keep it".into(), "Drop it".into()],
    }]);
    let farewell = rig
        .root
        .join(".factory/worktrees/coding")
        .join(format!("{SPRINT}-p-001-t-002/src/b.rs"));
    rig.agents.push_effect(vec![completed()], move || {
        fs::create_dir_all(farewell.parent().unwrap()).unwrap();
        fs::write(&farewell, "pub fn bye() {}\n").unwrap();
    });
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    let blocked = rig.settles(TaskStatus::BlockedUser).await;
    assert_eq!(blocked.id, TASK);
    let sibling = "p-001-demo/t-002";
    let mut ready = None;
    for _ in 0..500 {
        let task: TaskRecord = rig.repo.get(sibling).await.unwrap().unwrap();
        if task.status == TaskStatus::MergeReady {
            ready = Some(task);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        ready.is_some(),
        "the sibling reached its merge while the task waited"
    );
    let slots: Vec<AgentSlot> = rig.repo.list().await.unwrap();
    assert!(
        slots
            .iter()
            .all(|s| s.current_task.as_deref() != Some(TASK)),
        "the blocked task holds no slot: {slots:?}"
    );
    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.task.as_deref() == Some(sibling))
        .expect("the sibling's request");
    rig.repo
        .update::<PullRequestRecord>(&pull.id, |p| p.state = PrState::Merged)
        .await
        .unwrap();
    rig.repo
        .update::<TaskRecord>(sibling, |t| t.status = TaskStatus::Merged)
        .await
        .unwrap();

    rig.agents.push_hold(Vec::new());
    let question = rig.repo.list::<QuestionRecord>().await.unwrap().remove(0);
    tandem::foundry::orchestrator::scheduler::TaskScheduler::new(
        rig.repo.clone(),
        &tandem::foundry::config::FactoryConfig::default(),
    )
    .answer_question(
        &question.id,
        "Keep it",
        &Actor {
            kind: ActorKind::User,
            id: "me".into(),
        },
    )
    .await
    .unwrap();

    rig.settles(TaskStatus::Coding).await;
    let sibling: TaskRecord = rig.repo.get(sibling).await.unwrap().unwrap();
    assert_eq!(sibling.status, TaskStatus::Merged);
    let prompts = rig.prompts(SlotRole::Coder);
    assert!(
        prompts.last().is_some_and(|p| p.contains("Keep it")),
        "the answer reaches the coder: {prompts:?}"
    );
}

const OTHER: &str = "p-001-demo/t-002";

/// Writes the finished file of the paused task whose checkout the run is in, so
/// the order the resumed coders and reviewers spawn in does not matter. A run
/// writes nowhere else: the other task's checkout may still be rebasing.
fn finish_paused(checkout: &Path) {
    let name = checkout
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    for (task, file) in [("p-001-t-001", "a"), ("p-001-t-002", "b")] {
        if name == format!("{SPRINT}-{task}") {
            let text = format!("pub fn {file}_done() {{}}\n");
            fs::write(checkout.join(format!("src/{file}.rs")), text).unwrap();
        }
    }
}

impl Rig {
    fn worktrees(&self) -> PathBuf {
        self.root.join(".factory/worktrees")
    }

    fn preemptor(
        &self,
    ) -> Preemptor<FakeFoundryDb, SystemGit, Arc<WorkerRunner<FakeFoundryDb, MockAgentRunner>>>
    {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), &self.root));
        let (code, factory) = (self.root.join("code"), self.root.join(".factory"));
        Preemptor::new(
            Arc::new(Orchestrator::new(self.repo.clone(), sync)),
            self.repo.clone(),
            Arc::new(WorktreeManager::new(
                code.clone(),
                factory.clone(),
                SystemGit,
            )),
            self.workers.clone().expect("started"),
            PreemptConfig {
                checkpoint_timeout: Duration::from_millis(300),
                poll_interval: Duration::from_millis(10),
            },
        )
        .with_checkpoints(Arc::new(GitManager::new(code, factory, SystemGit)))
    }

    async fn task_named(&self, id: &str) -> TaskRecord {
        self.repo.get::<TaskRecord>(id).await.unwrap().unwrap()
    }

    async fn reaches(&self, id: &str, status: TaskStatus) -> TaskRecord {
        for _ in 0..3000 {
            let task = self.task_named(id).await;
            if task.status == status {
                return task;
            }
            assert!(
                !matches!(task.status, TaskStatus::Failed | TaskStatus::BlockedUser),
                "{id} ended {:?}; audit: {:?}",
                task.status,
                self.audit_actions().await
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "{id} never reached {status:?}: {:?}; audit: {:?}",
            self.task_named(id).await.status,
            self.audit_actions().await
        );
    }

    /// Two coders mid-task, each with a half-written file.
    async fn two_coding(mut self) -> Self {
        self = self.with_sibling().await;
        self.agents.push_hold(Vec::new());
        self.agents.push_hold(Vec::new());
        self.executing().await;
        self.start();
        for (task, dir, file) in [(TASK, "p-001-t-001", "a"), (OTHER, "p-001-t-002", "b")] {
            self.reaches(task, TaskStatus::Coding).await;
            for _ in 0..500 {
                if self.agents.requests().len() == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let dir = self.worktrees().join(format!("coding/{SPRINT}-{dir}"));
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::write(dir.join(format!("src/{file}.rs")), "// half\n").unwrap();
        }
        self
    }

    /// The hotfix's coder and reviewer.
    fn script_hotfix(&self) {
        let worktrees = self.worktrees();
        self.agents.push_effect(vec![completed()], move || {
            let hotfix = fs::read_dir(worktrees)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    name.starts_with("wt-hotfix-")
                })
                .expect("the hotfix worktree");
            fs::write(hotfix.join("fix.rs"), "pub fn fix() {}\n").unwrap();
        });
        self.agents.push(approve());
    }

    fn script_resumed(&self) {
        for _ in 0..4 {
            let mut events = vec![completed()];
            events.extend(approve());
            self.agents.push_effect_in(events, finish_paused);
        }
    }

    /// Records the hotfix's request as merged, and `file` as what it put on the
    /// local base branch.
    async fn merge_hotfix(&self, hotfix: &str, file: &str, text: &str) {
        let id = format!("{hotfix}/t-001");
        let pull = self
            .repo
            .list::<PullRequestRecord>()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.task.as_deref() == Some(id.as_str()))
            .expect("the hotfix request");
        let code = self.root.join("code");
        fs::create_dir_all(code.join(file).parent().unwrap()).unwrap();
        fs::write(code.join(file), text).unwrap();
        git(&code, &["add", file]);
        git(&code, &["commit", "-qm", "hotfix merged"]);
        self.repo
            .update::<PullRequestRecord>(&pull.id, |p| p.state = PrState::Merged)
            .await
            .unwrap();
        self.repo
            .update::<TaskRecord>(&id, |t| t.status = TaskStatus::Merged)
            .await
            .unwrap();
    }

    /// Verifies and cleans the merged hotfix, which pops the stack.
    async fn finish_hotfix(&self) {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), &self.root));
        let orchestrator = Arc::new(Orchestrator::new(self.repo.clone(), sync.clone()));
        let gate = VerifyGate::new(
            self.repo.clone(),
            orchestrator.clone(),
            sync,
            self.root.clone(),
            self.root.join("code"),
            None,
        );
        assert_eq!(gate.tick().await.unwrap(), Verified::Skipped);
        assert_eq!(gate.tick().await.unwrap(), Verified::Idle, "verified once");
        let cleaned = Cleaner::new(
            orchestrator,
            self.repo.clone(),
            LocalRemoteGit,
            self.root.join("code"),
            self.root.join(".factory"),
            Arc::new(|| 2_000_000_000.0),
        )
        .with_base_branch("trunk".into())
        .clean_if_due()
        .await
        .unwrap();
        assert!(cleaned.is_some(), "{:?}", self.audit_actions().await);
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

#[tokio::test]
async fn e2e_hotfix_preemption_and_resume() {
    let rig = Rig::new(ScriptedChecks::default()).await.two_coding().await;
    rig.script_hotfix();

    let started = rig
        .preemptor()
        .trigger_hotfix(user(), "Fix the login crash", "trunk")
        .await
        .unwrap();

    let state = rig.repo.factory_state().await.unwrap();
    let frame = &state.preempt_stack[0];
    assert_eq!(frame.checkpoints.len(), 2, "{frame:?}");
    for checkpoint in &frame.checkpoints {
        let subject = git(
            &rig.root.join("code"),
            &["log", "-1", "--format=%s", &checkpoint.sha],
        );
        assert_eq!(subject, "wip: preempt checkpoint");
    }

    let fix = format!("{}/t-001", started.id);
    rig.reaches(&fix, TaskStatus::MergeReady).await;
    let branch = format!("foundry/hotfix-{}", started.id);
    let remote = rig.root.join("remote.git");
    assert_eq!(
        git(&remote, &["show", &format!("{branch}:fix.rs")]),
        "pub fn fix() {}"
    );
    for task in [TASK, OTHER] {
        assert_eq!(rig.task_named(task).await.status, TaskStatus::Queued);
    }
    assert!(
        rig.forge.merge_calls().is_empty(),
        "the hotfix waits for /merge"
    );

    rig.script_resumed();
    rig.merge_hotfix(&started.id, "fix.rs", "pub fn fix() {}\n")
        .await;
    rig.finish_hotfix().await;

    let state = rig.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some(SPRINT));
    assert!(state.preempt_stack.is_empty());
    for (id, file) in [(TASK, "a"), (OTHER, "b")] {
        let task = rig.reaches(id, TaskStatus::MergeReady).await;
        let branch = task.branch_name.unwrap();
        let code = rig.root.join("code");
        assert_eq!(
            git(&remote, &["show", &format!("{branch}:src/{file}.rs")]),
            format!("pub fn {file}_done() {{}}")
        );
        let subjects = git(&code, &["log", "--format=%s", &branch]);
        assert!(subjects.contains("wip: preempt checkpoint"), "{subjects}");
        assert!(subjects.contains("hotfix merged"), "rebased: {subjects}");
    }
    let actions = rig.audit_actions().await;
    for action in ["orchestrator.hotfix_started", "orchestrator.hotfix_resumed"] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
}

#[tokio::test]
async fn a_resumed_task_that_conflicts_with_the_hotfix_goes_back_to_its_coder() {
    let rig = Rig::new(ScriptedChecks::default()).await.two_coding().await;
    rig.script_hotfix();
    let started = rig
        .preemptor()
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();
    rig.reaches(&format!("{}/t-001", started.id), TaskStatus::MergeReady)
        .await;

    rig.script_resumed();
    rig.merge_hotfix(&started.id, "src/a.rs", "pub fn hotfixed() {}\n")
        .await;
    rig.finish_hotfix().await;
    rig.reaches(OTHER, TaskStatus::MergeReady).await;

    let told: Vec<String> = rig
        .prompts(SlotRole::Coder)
        .into_iter()
        .filter(|p| p.contains("conflicts in: src/a.rs"))
        .collect();
    assert_eq!(told.len(), 1, "{:?}", rig.prompts(SlotRole::Coder));
    assert!(told[0].contains(TASK), "{}", told[0]);
}

#[tokio::test]
async fn a_worker_that_saves_its_work_for_a_hotfix_is_not_delivered() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.agents.push_until_told();
    rig.executing().await;
    rig.start();
    rig.settles(TaskStatus::Coding).await;
    for _ in 0..500 {
        if !rig.agents.requests().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fs::create_dir_all(rig.worktree().join("src")).unwrap();
    fs::write(rig.worktree().join("src/a.rs"), "// half\n").unwrap();
    rig.script_hotfix();

    let started = rig
        .preemptor()
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    rig.reaches(&format!("{}/t-001", started.id), TaskStatus::MergeReady)
        .await;
    assert_eq!(rig.agents.messages().len(), 1, "it was told to save");
    assert_eq!(rig.task().await.status, TaskStatus::Queued);
    let pushed: Vec<_> = rig
        .forge
        .calls()
        .into_iter()
        .filter(|c| matches!(c, ForgeCall::Push { branch } if branch == BRANCH))
        .collect();
    assert!(pushed.is_empty(), "half-done work stays local: {pushed:?}");
}

#[tokio::test]
async fn a_hotfix_that_cannot_be_recorded_leaves_the_sprint_working() {
    let rig = Rig::new(ScriptedChecks::default()).await.two_coding().await;
    rig.script_resumed();
    rig.repo.db().fail_next_apply();

    rig.preemptor()
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap_err();

    let state = rig.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert!(state.preempt_stack.is_empty());
    for (id, file) in [(TASK, "a"), (OTHER, "b")] {
        let task = rig.reaches(id, TaskStatus::MergeReady).await;
        let branch = task.branch_name.unwrap();
        let code = rig.root.join("code");
        let history = git(&code, &["log", "-p", "--format=%s", &branch]);
        assert!(history.contains("wip: preempt checkpoint"), "{history}");
        assert!(history.contains("+// half"), "no edit is lost: {history}");
        assert_eq!(
            git(&code, &["show", &format!("{branch}:src/{file}.rs")]),
            format!("pub fn {file}_done() {{}}")
        );
    }
}
