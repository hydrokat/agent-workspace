use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tandem::factory::foundry_db::models::*;
use tandem::factory::foundry_db::repo::Repo;
use tandem::factory::foundry_db::sync::MarkdownSync;
use tandem::factory::foundry_db::{FakeFoundryDb, bootstrap};
use tandem::factory::orchestrator::contract::BEHAVIORAL_CONTRACT;
use tandem::factory::orchestrator::preempt::WorkerControl;
use tandem::factory::orchestrator::runner::{
    RunnerConfig, RunnerError, SessionFactory, SlotAccess, WorkerRunner, WorkerSpec,
};
use tandem::factory::sdk::fake::{FakeLog, FakeSession};
use tandem::factory::sdk::session::{NO_WORKTREE_EDITS, PermissionReply};
use tandem::factory::sdk::{AgentEvent, AgentSession, PermissionPolicy, SdkError, SessionConfig};

const TASK_ID: &str = "p-001-demo/t-001";
const IMPL: &str = "# Implementation Plan: Demo\n\n## Tasks\n- [ ] t-001: [New Feature] First\n";
const TASK_MD: &str = "# t-001: First\n\n## Objectives\n- [ ] first\n- [ ] second\n\n## Affected Paths\n- `src/one.rs`\n\n## Depends On\n- None\n\n## Status\n- [ ] Pending\n";

struct Opened {
    config: Arc<Mutex<Option<SessionConfig>>>,
    log: Arc<Mutex<FakeLog>>,
}

struct Captured {
    inner: FakeSession,
    config: Arc<Mutex<Option<SessionConfig>>>,
}

impl AgentSession for Captured {
    fn start(&mut self, config: &SessionConfig, prompt: &str) -> Result<(), SdkError> {
        *self.config.lock().unwrap() = Some(config.clone());
        self.inner.start(config, prompt)
    }

    fn send(&mut self, text: &str) -> Result<(), SdkError> {
        self.inner.send(text)
    }

    fn next_event(&mut self, timeout: Duration) -> Result<Option<AgentEvent>, SdkError> {
        self.inner.next_event(timeout)
    }

    fn interrupt(&mut self) -> Result<(), SdkError> {
        self.inner.interrupt()
    }

    fn respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
    ) -> Result<(), SdkError> {
        self.inner.respond_permission(request_id, reply)
    }

    fn close(&mut self) -> Result<(), SdkError> {
        self.inner.close()
    }
}

#[derive(Clone, Default)]
struct Script {
    events: Arc<Mutex<Vec<Vec<AgentEvent>>>>,
    hold_open: Arc<Mutex<bool>>,
    opened: Arc<Mutex<Vec<Opened>>>,
}

impl Script {
    fn with(events: Vec<AgentEvent>) -> Self {
        let script = Self::default();
        script.events.lock().unwrap().push(events);
        script
    }

    fn held_open() -> Self {
        let script = Self::default();
        *script.hold_open.lock().unwrap() = true;
        script
    }

    fn opened(&self) -> usize {
        self.opened.lock().unwrap().len()
    }

    fn config(&self, n: usize) -> SessionConfig {
        self.opened.lock().unwrap()[n]
            .config
            .lock()
            .unwrap()
            .clone()
            .expect("session was started")
    }

    fn log(&self, n: usize) -> FakeLog {
        self.opened.lock().unwrap()[n].log.lock().unwrap().clone()
    }
}

impl SessionFactory for Script {
    fn open(&self) -> Box<dyn AgentSession + Send> {
        let mut queued = self.events.lock().unwrap();
        let events = if queued.is_empty() {
            Vec::new()
        } else {
            queued.remove(0)
        };
        let mut session = FakeSession::new(events);
        if *self.hold_open.lock().unwrap() {
            session = session.hold_open();
        }
        let config = Arc::new(Mutex::new(None));
        self.opened.lock().unwrap().push(Opened {
            config: config.clone(),
            log: session.shared_log(),
        });
        Box::new(Captured {
            inner: session,
            config,
        })
    }
}

#[derive(Default)]
struct FakeAccess {
    issued: Mutex<Vec<u32>>,
    revoked: Mutex<Vec<u32>>,
}

impl SlotAccess for FakeAccess {
    fn socket(&self) -> PathBuf {
        PathBuf::from("/tmp/foundry-test.sock")
    }

    fn issue(&self, slot: u32) -> String {
        self.issued.lock().unwrap().push(slot);
        format!("token-for-slot-{slot}")
    }

    fn revoke(&self, slot: u32) {
        self.revoked.lock().unwrap().push(slot);
    }
}

struct Fixture {
    root: PathBuf,
    factory: PathBuf,
    repo: Repo<FakeFoundryDb>,
    runner: Arc<WorkerRunner<FakeFoundryDb>>,
    script: Script,
    access: Arc<FakeAccess>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn config() -> RunnerConfig {
    RunnerConfig {
        job_timeout: Duration::from_secs(30),
        poll: Duration::from_millis(10),
        ..RunnerConfig::default()
    }
}

async fn fixture(script: Script, config: RunnerConfig) -> Fixture {
    let root = std::env::temp_dir().join(format!("foundry-runner-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    for (rel, text) in [
        ("specs/p-001-demo/impl.md", IMPL),
        ("specs/p-001-demo/t-001.md", TASK_MD),
    ] {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let factory = bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    sync.sync_all().await.unwrap();
    let access = Arc::new(FakeAccess::default());
    let runner = Arc::new(WorkerRunner::new(
        repo.clone(),
        sync,
        factory.clone(),
        Arc::new(script.clone()),
        Some(access.clone()),
        config,
    ));
    repo.put(slot(1, SlotStatus::IdlePub)).await.unwrap();
    Fixture {
        root,
        factory,
        repo,
        runner,
        script,
        access,
    }
}

fn slot(index: u32, status: SlotStatus) -> AgentSlot {
    AgentSlot {
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: format!("Dwarf {index}"),
        dwarf_role: "Mason".into(),
        tech_role: "backend".into(),
        status,
        current_task: None,
        pid: Some(4242),
        heartbeat_at: None,
        room: "forge".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "idle".into(),
        mood: "ok".into(),
        last_task: None,
        prs_merged: 0,
    }
}

impl Fixture {
    fn worktree(&self) -> PathBuf {
        let path = self
            .factory
            .join("worktrees/wt-sprint-s-001-demo-task-p-039-t-001");
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn spec(&self, worktree: PathBuf) -> WorkerSpec {
        WorkerSpec {
            slot: 1,
            task: TASK_ID.to_string(),
            worktree,
            read_only: false,
            answers: vec![("Which crate?".to_string(), "tandem".to_string())],
        }
    }

    async fn runs(&self) -> Vec<WorkerRunRecord> {
        self.repo.list().await.unwrap()
    }

    async fn slot(&self) -> AgentSlot {
        self.repo.get("slot-1").await.unwrap().unwrap()
    }
}

fn result(input: u64, output: u64, cost: f64) -> AgentEvent {
    AgentEvent::Result {
        session_id: "11111111-1111-4111-8111-111111111111".into(),
        subtype: "success".into(),
        is_error: false,
        num_turns: 3,
        cost_usd: Some(cost),
        input_tokens: Some(input),
        output_tokens: Some(output),
    }
}

fn init(mode: &str) -> AgentEvent {
    AgentEvent::Init {
        session_id: "11111111-1111-4111-8111-111111111111".into(),
        model: Some("claude-sonnet-4-6".into()),
        api_key_source: None,
        permission_mode: Some(mode.into()),
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_worker_run_is_recorded_with_its_tokens_and_cost() {
    let script = Script::with(vec![
        init("auto"),
        AgentEvent::AssistantText("working".into()),
        result(100, 50, 0.02),
        result(10, 5, 0.01),
    ]);
    let fx = fixture(script, config()).await;
    let worktree = fx.worktree();

    let outcome = fx
        .runner
        .run_worker(fx.spec(worktree.clone()))
        .await
        .unwrap();

    assert_eq!(outcome.status, "DONE");
    assert_eq!(outcome.tokens_used, 165);
    assert!((outcome.cost_usd - 0.03).abs() < 1e-9);
    assert_eq!(outcome.permission_fallback, None);

    let runs = fx.runs().await;
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.runner_type, RunnerType::LocalWorktree);
    assert_eq!(run.task, TASK_ID);
    assert_eq!(run.status, "DONE");
    assert_eq!(run.tokens_used, 165);
    assert!(
        run.log_path
            .as_deref()
            .is_some_and(|p| Path::new(p).starts_with(fx.factory.join("logs")))
    );

    let slot = fx.slot().await;
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert_eq!(slot.current_task, None);
    assert_eq!(slot.last_task.as_deref(), Some(TASK_ID));
    let task: TaskRecord = fx.repo.get(TASK_ID).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::InProgress);
    assert_eq!(
        task.worktree_path.as_deref(),
        Some(worktree.canonicalize().unwrap().to_str().unwrap())
    );
}

#[tokio::test]
async fn the_session_starts_pinned_with_auto_permissions_and_a_scoped_prompt() {
    let fx = fixture(
        Script::with(vec![init("auto"), result(1, 1, 0.0)]),
        config(),
    )
    .await;
    let worktree = fx.worktree();

    fx.runner
        .run_worker(fx.spec(worktree.clone()))
        .await
        .unwrap();

    let config = fx.script.config(0);
    assert_eq!(config.cwd, worktree.canonicalize().unwrap());
    assert_eq!(config.permission, PermissionPolicy::Auto);
    assert!(!config.permission_prompts);
    assert!(
        !config
            .disallowed_tools
            .contains(&NO_WORKTREE_EDITS.to_string())
    );
    assert_eq!(config.tandem_env["TANDEM_ROLE"], "worker");
    assert_eq!(config.tandem_env["TANDEM_SLOT"], "1");
    assert_eq!(
        config.tandem_env["TANDEM_FOUNDRY_SOCKET"],
        "/tmp/foundry-test.sock"
    );
    assert_eq!(
        config.tandem_env["TANDEM_FOUNDRY_TOKEN"],
        "token-for-slot-1"
    );
    assert!(config.env.is_empty());

    let prompt = fx.script.log(0).prompts.remove(0);
    assert!(prompt.contains(TASK_ID), "{prompt}");
    assert!(prompt.contains("src/one.rs"), "{prompt}");
    assert!(
        prompt.contains("Which crate?") && prompt.contains("tandem"),
        "{prompt}"
    );
    assert!(prompt.contains(BEHAVIORAL_CONTRACT), "{prompt}");
    assert_eq!(*fx.access.issued.lock().unwrap(), [1]);
    assert_eq!(*fx.access.revoked.lock().unwrap(), [1]);
}

#[tokio::test]
async fn read_only_roles_cannot_edit_inside_the_worktree() {
    let fx = fixture(
        Script::with(vec![init("auto"), result(1, 1, 0.0)]),
        config(),
    )
    .await;
    let mut spec = fx.spec(fx.worktree());
    spec.read_only = true;

    fx.runner.run_worker(spec).await.unwrap();

    let config = fx.script.config(0);
    assert!(
        config
            .disallowed_tools
            .contains(&NO_WORKTREE_EDITS.to_string())
    );
    assert_eq!(config.permission, PermissionPolicy::Auto);
}

#[tokio::test]
async fn a_session_that_did_not_start_in_auto_mode_is_reported() {
    let fx = fixture(
        Script::with(vec![init("default"), result(1, 1, 0.0)]),
        config(),
    )
    .await;

    let outcome = fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    assert_eq!(outcome.permission_fallback.as_deref(), Some("default"));
    let audits: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    let noted: Vec<_> = audits
        .iter()
        .filter(|a| a.action == "worker.permission_fallback")
        .collect();
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0].details["mode"], "default");
    assert_eq!(noted[0].details["task"], TASK_ID);
}

#[tokio::test]
async fn a_permission_prompt_is_denied_instead_of_awaited() {
    let script = Script::with(vec![
        init("auto"),
        AgentEvent::PermissionRequest {
            request_id: "req-1".into(),
            tool: "Bash".into(),
            input: serde_json::json!({"command": "rm -rf /"}),
        },
        result(1, 1, 0.0),
    ]);
    let fx = fixture(script, config()).await;

    let outcome = fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    assert_eq!(outcome.status, "DONE");
    let replies = fx.script.log(0).replies;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].0, "req-1");
    assert!(matches!(replies[0].1, PermissionReply::Deny { .. }));
}

#[tokio::test]
async fn worker_cwd_pinned_to_worktree() {
    let fx = fixture(Script::default(), config()).await;
    let outside = fx.root.join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    let link = fx.factory.join("worktrees/wt-link");
    symlink(&outside, &link).unwrap();
    let inside = fx.worktree();
    let escape = inside.join("..").join("..").join("..");

    for bad in [
        outside.clone(),
        link,
        fx.factory.join("worktrees"),
        fx.root.clone(),
        escape,
        fx.factory.join("worktrees/wt-missing"),
        PathBuf::from("relative/path"),
    ] {
        let error = fx
            .runner
            .run_worker(fx.spec(bad.clone()))
            .await
            .unwrap_err();
        assert!(matches!(error, RunnerError::Cwd(_)), "{bad:?}: {error:?}");
    }
    assert_eq!(fx.script.opened(), 0);
    assert!(fx.runs().await.is_empty());
    assert_eq!(fx.slot().await.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn worker_logs_are_0600_and_redacted() {
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let script = Script::with(vec![
        init("auto"),
        AgentEvent::AssistantText(format!("token is {secret}")),
        AgentEvent::ToolUse {
            name: "Bash".into(),
            summary: format!("curl -H 'Authorization: Bearer {secret}'"),
        },
        AgentEvent::Error(format!("failed with {secret}")),
        result(1, 1, 0.0),
    ]);
    let fx = fixture(script, config()).await;

    fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    let run = fx.runs().await.remove(0);
    let log = PathBuf::from(run.log_path.unwrap());
    let text = fs::read_to_string(&log).unwrap();
    assert!(!text.is_empty());
    assert!(!text.contains(secret), "{text}");
    assert!(text.contains("token is"), "{text}");
    assert_eq!(mode(&log), 0o600);
}

#[tokio::test]
async fn a_log_is_rotated_at_its_cap() {
    let events: Vec<AgentEvent> = (0..40)
        .map(|n| AgentEvent::AssistantText(format!("line {n} {}", "x".repeat(60))))
        .collect();
    let config = RunnerConfig {
        log_cap: 512,
        ..config()
    };
    let fx = fixture(Script::with(events), config).await;

    fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    let run = fx.runs().await.remove(0);
    let log = PathBuf::from(run.log_path.unwrap());
    assert!(fs::metadata(&log).unwrap().len() <= 512);
    let rotated = log.with_extension("1.jsonl");
    assert!(rotated.exists());
    assert_eq!(mode(&rotated), 0o600);
}

#[tokio::test]
async fn a_job_that_outlives_its_timeout_is_stopped() {
    let config = RunnerConfig {
        job_timeout: Duration::from_millis(150),
        ..config()
    };
    let fx = fixture(Script::held_open(), config).await;

    let outcome = fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    assert_eq!(outcome.status, "TIMED_OUT");
    assert!(fx.script.log(0).closed);
    assert_eq!(fx.runs().await[0].status, "TIMED_OUT");
    let slot = fx.slot().await;
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert_eq!(slot.current_task, None);
}

#[tokio::test]
async fn a_session_that_fails_to_start_leaves_the_slot_free() {
    let script = Script::with(vec![AgentEvent::Error("boom".into())]);
    let fx = fixture(script, config()).await;

    let outcome = fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    assert_eq!(outcome.status, "FAILED");
    assert_eq!(fx.slot().await.status, SlotStatus::IdlePub);
    assert_eq!(*fx.access.revoked.lock().unwrap(), [1]);
}

#[tokio::test]
async fn terminated_agent_consumes_zero_tokens() {
    let fx = fixture(Script::held_open(), config()).await;
    let worktree = fx.worktree();
    let running = {
        let runner = fx.runner.clone();
        let spec = fx.spec(worktree.clone());
        tokio::spawn(async move { runner.run_worker(spec).await })
    };
    while fx.script.opened() == 0 || fx.slot().await.status != SlotStatus::Working {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    fx.runner.terminate_slot(1).await.unwrap();

    let outcome = running.await.unwrap().unwrap();
    assert_eq!(outcome.status, "TERMINATED");
    let slot = fx.slot().await;
    assert_eq!(slot.status, SlotStatus::TerminatedQuarters);
    assert_eq!(slot.pid, None);
    assert_eq!(slot.current_task, None);
    assert!(fx.script.log(0).closed);
    let tokens_after_stop = fx.runs().await[0].tokens_used;

    let error = fx
        .runner
        .run_worker(fx.spec(worktree.clone()))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::SlotTerminated(1)), "{error:?}");
    assert_eq!(fx.script.opened(), 1);
    assert_eq!(fx.script.log(0).prompts.len(), 1);
    assert_eq!(fx.runs().await.len(), 1);
    assert_eq!(fx.runs().await[0].tokens_used, tokens_after_stop);
}

#[tokio::test]
async fn a_terminated_slot_runs_again_only_after_it_is_woken() {
    let fx = fixture(Script::default(), config()).await;
    fx.runner.terminate_slot(1).await.unwrap();
    assert_eq!(fx.slot().await.status, SlotStatus::TerminatedQuarters);
    assert!(matches!(
        fx.runner.wake_slot(9).await,
        Err(RunnerError::NoSuchSlot(9))
    ));

    fx.runner.wake_slot(1).await.unwrap();
    assert_eq!(fx.slot().await.status, SlotStatus::WakingUp);
    fx.script
        .events
        .lock()
        .unwrap()
        .push(vec![init("auto"), result(5, 5, 0.0)]);

    let outcome = fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    assert_eq!(outcome.tokens_used, 10);
    assert_eq!(fx.slot().await.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn waking_a_slot_that_was_not_terminated_changes_nothing() {
    let fx = fixture(Script::default(), config()).await;

    fx.runner.wake_slot(1).await.unwrap();

    assert_eq!(fx.slot().await.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn a_busy_slot_refuses_a_second_job() {
    let fx = fixture(Script::held_open(), config()).await;
    let worktree = fx.worktree();
    let first = {
        let runner = fx.runner.clone();
        let spec = fx.spec(worktree.clone());
        tokio::spawn(async move { runner.run_worker(spec).await })
    };
    while fx.slot().await.status != SlotStatus::Working {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let error = fx.runner.run_worker(fx.spec(worktree)).await.unwrap_err();

    assert!(matches!(error, RunnerError::SlotBusy(1)), "{error:?}");
    fx.runner.terminate_slot(1).await.unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(fx.script.opened(), 1);
}

#[tokio::test]
async fn a_hotfix_checkpoint_request_reaches_the_running_worker() {
    let fx = fixture(Script::held_open(), config()).await;
    let running = {
        let runner = fx.runner.clone();
        let spec = fx.spec(fx.worktree());
        tokio::spawn(async move { runner.run_worker(spec).await })
    };
    while fx.slot().await.status != SlotStatus::Working {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let working = fx.slot().await;

    fx.runner.request_checkpoint(&working, TASK_ID).unwrap();
    loop {
        if fx.script.log(0).prompts.len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let note = fx.script.log(0).prompts[1].clone();
    assert!(
        note.contains(TASK_ID) && note.contains("checkpoint"),
        "{note}"
    );

    fx.runner.interrupt(&working).unwrap();
    while fx.script.log(0).interrupts == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fx.runner.terminate_slot(1).await.unwrap();
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn controlling_a_slot_with_no_worker_is_refused() {
    let fx = fixture(Script::default(), config()).await;
    let idle = fx.slot().await;

    assert!(fx.runner.request_checkpoint(&idle, TASK_ID).is_err());
    assert!(fx.runner.interrupt(&idle).is_err());
}

#[tokio::test]
async fn ticks_made_while_the_worker_ran_are_reconciled_when_it_exits() {
    let fx = fixture(
        Script::with(vec![init("auto"), result(1, 1, 0.0)]),
        config(),
    )
    .await;
    let before: TaskRecord = fx.repo.get(TASK_ID).await.unwrap().unwrap();
    assert_eq!(before.objectives_done, 0);
    fs::write(
        fx.root.join("specs/p-001-demo/t-001.md"),
        TASK_MD.replacen("- [ ] first", "- [x] first", 1),
    )
    .unwrap();

    fx.runner.run_worker(fx.spec(fx.worktree())).await.unwrap();

    let after: TaskRecord = fx.repo.get(TASK_ID).await.unwrap().unwrap();
    assert_eq!(after.objectives_done, 1);
    assert_eq!(after.objectives_total, 2);
    assert!(
        (after.progress_pct - 50.0).abs() < 1.0,
        "{}",
        after.progress_pct
    );
}

#[tokio::test]
async fn a_missing_slot_or_task_is_refused_before_a_session_opens() {
    let fx = fixture(Script::default(), config()).await;
    let worktree = fx.worktree();
    let mut spec = fx.spec(worktree.clone());
    spec.slot = 7;
    assert!(matches!(
        fx.runner.run_worker(spec).await,
        Err(RunnerError::NoSuchSlot(7))
    ));
    let mut spec = fx.spec(worktree);
    spec.task = "p-001-demo/t-099".into();
    assert!(matches!(
        fx.runner.run_worker(spec).await,
        Err(RunnerError::NoSuchTask(_))
    ));
    assert_eq!(fx.script.opened(), 0);
}

#[tokio::test]
async fn a_setup_failure_frees_the_slot_and_revokes_its_token() {
    let fx = fixture(Script::default(), config()).await;
    let worktree = fx.worktree();
    fs::remove_dir_all(fx.factory.join("logs")).unwrap();
    fs::write(fx.factory.join("logs"), "not a directory").unwrap();

    let error = fx.runner.run_worker(fx.spec(worktree)).await.unwrap_err();

    assert!(matches!(error, RunnerError::Storage(_)), "{error:?}");
    let slot = fx.slot().await;
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert_eq!(slot.current_task, None);
    assert_eq!(fx.script.opened(), 0);
    assert!(fx.runs().await.is_empty());
}
