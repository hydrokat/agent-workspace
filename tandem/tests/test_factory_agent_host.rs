mod common;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use common::TempDir;
use common::factory_fixture::user_caller;
use tandem::factory::broker::job::job_dir;
use tandem::factory::sdk::auth::SecretLookup;
use tandem::factory::sdk::control::{self, ControlCommand};
use tandem::factory::sdk::fake::FakeSession;
use tandem::factory::sdk::host::{
    Clock, HOST_CONFIG_VERSION, HostConfig, HostDeps, HostExit, SystemClock, TRANSCRIPT_FILE,
    append_transcript, load_host_config, run, write_host_config,
};
use tandem::factory::sdk::permission::Decision;
use tandem::factory::sdk::status::{AgentState, AgentStatus, read_status};
use tandem::factory::sdk::{AgentEvent, AgentSession, PermissionReply, SdkError, SessionConfig};
use tandem::factory::settings;
use tandem::factory::store::FactoryStore;

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

struct Fixture {
    _tmp: TempDir,
    ws: PathBuf,
    store: FactoryStore,
    job: PathBuf,
    config: HostConfig,
}

fn fixture() -> Fixture {
    let tmp = TempDir::new();
    let ws = tmp.path().canonicalize().unwrap();
    let wt = ws.join("worktrees").join("r-01");
    std::fs::create_dir_all(&wt).unwrap();
    let store = FactoryStore::new(&ws);
    store.ensure().unwrap();
    let job = job_dir(&store, "r-01", "develop", 1);
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("prompt.md"), "do the thing").unwrap();
    let config = HostConfig {
        version: HOST_CONFIG_VERSION,
        run_id: "r-01".to_string(),
        stage: "develop".to_string(),
        attempt: 1,
        role: "senior-backend-dev".to_string(),
        model: "claude-sonnet-4-6".to_string(),
        read_only: false,
        allowed_tools: vec!["Read".to_string()],
        disallowed_tools: vec![],
        cwd: wt,
        prompt_file: job.join("prompt.md"),
        resume_session_id: None,
        time_limit_secs: 600,
        max_turns: 50,
    };
    write_host_config(&job, &config).unwrap();
    Fixture {
        _tmp: tmp,
        ws,
        store,
        job,
        config,
    }
}

#[derive(Default)]
struct Keys(BTreeMap<String, String>);

impl SecretLookup for Keys {
    fn env(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
    fn tmux_global_env(&self, _: &str) -> Option<String> {
        None
    }
    fn keychain(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

struct StepClock {
    calls: Cell<u64>,
    step_ms: u64,
}

impl StepClock {
    fn new(step_ms: u64) -> Self {
        Self {
            calls: Cell::new(0),
            step_ms,
        }
    }
}

impl Clock for StepClock {
    fn elapsed(&self) -> Duration {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        Duration::from_millis(n * self.step_ms)
    }
    fn now(&self) -> f64 {
        1_000.0 + (self.calls.get() * self.step_ms) as f64 / 1000.0
    }
}

fn init(source: Option<&str>) -> AgentEvent {
    AgentEvent::Init {
        session_id: "7f3c0000-0000-4000-8000-000000000001".to_string(),
        model: Some("claude-sonnet-4-6".to_string()),
        api_key_source: source.map(str::to_string),
        permission_mode: Some("auto".to_string()),
    }
}

fn result_ok() -> AgentEvent {
    AgentEvent::Result {
        session_id: "7f3c0000-0000-4000-8000-000000000001".to_string(),
        subtype: "success".to_string(),
        is_error: false,
        num_turns: 12,
        cost_usd: Some(0.84),
        input_tokens: Some(41_000),
        output_tokens: Some(6_000),
    }
}

fn run_with(
    f: &Fixture,
    session: &mut FakeSession,
    keys: &Keys,
    host_env: BTreeMap<String, String>,
    clock: &dyn Clock,
) -> (HostExit, String) {
    let mut out = Vec::new();
    let exit = {
        let mut deps = HostDeps {
            session,
            lookup: keys,
            host_env,
            out: &mut out,
            clock,
            poll: Duration::from_millis(5),
        };
        run(&f.store, &f.ws, &f.job, &mut deps)
    };
    (exit, String::from_utf8(out).unwrap())
}

#[test]
fn completes_and_records_status_transcript_and_usage() {
    let f = fixture();
    let mut session = FakeSession::new(vec![
        init(None),
        AgentEvent::AssistantText("Reading prompt.md".to_string()),
        AgentEvent::ToolUse {
            name: "Edit".to_string(),
            summary: "src/lib.rs".to_string(),
        },
        result_ok(),
    ]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert_eq!(exit.code(), 0);
    assert!(out.contains("auth: Subscription"), "{out}");
    assert!(out.contains("tool Edit src/lib.rs"), "{out}");
    assert!(out.contains("completed"), "{out}");

    let log = session.log();
    assert!(log.closed);
    assert!(log.prompts[0].contains("prompt.md"), "{:?}", log.prompts);

    let status = read_status(&f.job).unwrap();
    assert_eq!(status.state, AgentState::Completed);
    assert_eq!(status.turns, 12);
    assert_eq!(status.cost_usd, Some(0.84));
    assert_eq!(status.input_tokens, Some(41_000));
    assert_eq!(status.last_tool.as_deref(), Some("Edit src/lib.rs"));
    assert!(status.session_id.is_some());

    let transcript = std::fs::read_to_string(f.job.join(TRANSCRIPT_FILE)).unwrap();
    assert!(transcript.lines().count() >= 4, "{transcript}");

    let events = std::fs::read_to_string(f.store.root.join("events.jsonl")).unwrap();
    let sessions: Vec<&str> = events
        .lines()
        .filter(|l| l.contains("\"agent.sdk_session\""))
        .collect();
    assert_eq!(sessions.len(), 2, "{events}");
    assert!(
        sessions[0].contains("\"phase\":\"started\""),
        "{}",
        sessions[0]
    );
    assert!(
        sessions[1].contains("\"phase\":\"finished\""),
        "{}",
        sessions[1]
    );
    assert!(
        sessions[1].contains("\"state\":\"completed\""),
        "{}",
        sessions[1]
    );
    assert!(
        sessions[1].contains("\"job\":\"r-01.develop.1\""),
        "{}",
        sessions[1]
    );
    assert!(
        sessions[1].contains("\"id\":\"agent-host\""),
        "{}",
        sessions[1]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.job.join("status.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn error_result_fails_with_exit_2() {
    let f = fixture();
    let mut session = FakeSession::new(vec![
        init(None),
        AgentEvent::Result {
            session_id: "s".to_string(),
            subtype: "error_max_turns".to_string(),
            is_error: true,
            num_turns: 50,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
        },
    ]);
    let (exit, _) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit.code(), 2);
    let status = read_status(&f.job).unwrap();
    assert_eq!(status.state, AgentState::Failed);
    assert!(status.error.unwrap().contains("error_max_turns"));
}

#[test]
fn session_end_without_result_fails() {
    let f = fixture();
    let mut session = FakeSession::new(vec![init(None)]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Failed);
    assert!(out.contains("session ended before a result"), "{out}");
    let status = read_status(&f.job).unwrap();
    assert_eq!(status.state, AgentState::Failed);
    assert_eq!(
        status.error.as_deref(),
        Some("session ended before a result")
    );
}

#[test]
fn subscription_mode_refuses_reported_api_key() {
    let f = fixture();
    let mut session = FakeSession::new(vec![init(Some("ANTHROPIC_API_KEY")), result_ok()]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Failed);
    assert!(out.contains("auth mismatch"), "{out}");
}

#[test]
fn subscription_mode_refuses_key_in_host_env_before_start() {
    let f = fixture();
    let mut env = BTreeMap::new();
    env.insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    let mut session = FakeSession::new(vec![init(None), result_ok()]);
    let (exit, out) = run_with(&f, &mut session, &Keys::default(), env, &StepClock::new(10));
    assert_eq!(exit, HostExit::Failed);
    assert!(session.log().prompts.is_empty(), "session must not start");
    assert!(!out.contains(KEY));
}

#[test]
fn api_key_mode_injects_key_and_requires_reported_source() {
    let f = fixture();
    settings::set(
        &f.store,
        "claude_auth_mode",
        "api_key",
        "alice",
        &user_caller(),
    )
    .unwrap();

    let mut session = FakeSession::new(vec![init(Some("ANTHROPIC_API_KEY")), result_ok()]);
    let mut keys = Keys::default();
    keys.0
        .insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    let (exit, out) = run_with(
        &f,
        &mut session,
        &keys,
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert!(out.contains("auth: API key"));
    assert!(!out.contains(KEY), "key must never be rendered");
    for file in ["status.json", TRANSCRIPT_FILE, "host.json"] {
        let raw = std::fs::read_to_string(f.job.join(file)).unwrap();
        assert!(!raw.contains(KEY), "{file} leaks the key");
    }

    let mut session = FakeSession::new(vec![init(Some("none")), result_ok()]);
    let (exit, _) = run_with(
        &f,
        &mut session,
        &keys,
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Failed, "CLI ignored the key: fail closed");
}

#[test]
fn api_key_mode_without_key_fails_before_start() {
    let f = fixture();
    settings::set(
        &f.store,
        "claude_auth_mode",
        "api_key",
        "alice",
        &user_caller(),
    )
    .unwrap();
    let mut session = FakeSession::new(vec![init(Some("ANTHROPIC_API_KEY")), result_ok()]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Failed);
    assert!(session.log().prompts.is_empty());
    assert!(out.contains("API key not found"), "{out}");
}

type Tamper = dyn Fn(&mut HostConfig, &Fixture);

#[test]
fn tampered_host_config_is_rejected_with_exit_4() {
    let cases: Vec<Box<Tamper>> = vec![
        Box::new(|c, _| c.model = "--dangerously-skip-permissions".to_string()),
        Box::new(|c, f| c.cwd = f.ws.clone()),
        Box::new(|c, _| c.cwd = PathBuf::from("/tmp")),
        Box::new(|c, _| c.allowed_tools = vec!["--bypass".to_string()]),
        Box::new(|c, _| c.time_limit_secs = 0),
        Box::new(|c, _| c.max_turns = 0),
        Box::new(|c, _| c.prompt_file = PathBuf::from("/etc/hosts")),
        Box::new(|c, _| c.resume_session_id = Some("../../x".to_string())),
        Box::new(|c, _| c.version = 99),
    ];
    for (i, mutate) in cases.iter().enumerate() {
        let f = fixture();
        let mut cfg = f.config.clone();
        mutate(&mut cfg, &f);
        write_host_config(&f.job, &cfg).unwrap();
        let mut session = FakeSession::new(vec![init(None), result_ok()]);
        let (exit, _) = run_with(
            &f,
            &mut session,
            &Keys::default(),
            BTreeMap::new(),
            &StepClock::new(10),
        );
        assert_eq!(exit, HostExit::ConfigInvalid, "case {i}");
        assert_eq!(exit.code(), 4);
        assert!(session.log().prompts.is_empty(), "case {i}");
    }
}

#[test]
fn host_json_unknown_fields_and_outside_job_dir_rejected() {
    let f = fixture();
    let mut raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(f.job.join("host.json")).unwrap()).unwrap();
    raw["permission_mode"] = serde_json::json!("bypassPermissions");
    std::fs::write(f.job.join("host.json"), raw.to_string()).unwrap();
    assert!(load_host_config(&f.store, &f.ws, &f.job).is_err());

    let outside = f.ws.join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    assert!(load_host_config(&f.store, &f.ws, &outside).is_err());

    #[cfg(unix)]
    {
        let link = f.store.root.join("runs").join("link-job");
        std::os::unix::fs::symlink(&f.job, &link).unwrap();
        assert!(load_host_config(&f.store, &f.ws, &link).is_err());
    }
}

#[test]
fn control_inbox_orders_validates_and_bounds() {
    let f = fixture();
    control::enqueue(
        &f.job,
        &ControlCommand::Message {
            text: "hi".to_string(),
        },
    )
    .unwrap();
    control::enqueue(&f.job, &ControlCommand::Interrupt).unwrap();
    assert!(
        control::enqueue(
            &f.job,
            &ControlCommand::Message {
                text: " ".to_string()
            }
        )
        .is_err()
    );
    assert!(
        control::enqueue(
            &f.job,
            &ControlCommand::Message {
                text: "a\u{1b}[2J".to_string()
            }
        )
        .is_err()
    );
    let huge = "x".repeat(control::MAX_MESSAGE_CHARS + 1);
    assert!(control::enqueue(&f.job, &ControlCommand::Message { text: huge }).is_err());

    let dir = control::control_dir(&f.job);
    std::fs::write(dir.join("00000000000000000000-junk.json"), "{not json").unwrap();
    std::fs::write(
        dir.join("00000000000000000001-bad.json"),
        r#"{"kind":"shell","cmd":"rm"}"#,
    )
    .unwrap();

    let cmds = control::drain(&f.job);
    assert_eq!(
        cmds,
        vec![
            ControlCommand::Message {
                text: "hi".to_string()
            },
            ControlCommand::Interrupt
        ]
    );
    assert!(
        control::drain(&f.job).is_empty(),
        "drained files are removed"
    );

    for _ in 0..control::MAX_QUEUED {
        control::enqueue(&f.job, &ControlCommand::Interrupt).unwrap();
    }
    assert!(matches!(
        control::enqueue(&f.job, &ControlCommand::Stop),
        Err(control::ControlError::Full)
    ));
}

#[test]
fn stop_message_and_interrupt_drive_the_session() {
    let f = fixture();
    control::enqueue(
        &f.job,
        &ControlCommand::Message {
            text: "also add tests".to_string(),
        },
    )
    .unwrap();
    control::enqueue(&f.job, &ControlCommand::Interrupt).unwrap();
    let mut session = FakeSession::new(vec![init(None), result_ok()]).hold_open();
    let job = f.job.clone();
    let stopper = std::thread::spawn(move || {
        for _ in 0..200 {
            if read_status(&job).is_some_and(|s| s.state == AgentState::AwaitingInput) {
                control::enqueue(&job, &ControlCommand::Stop).unwrap();
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    });
    let clock = SystemClock::default();
    let (exit, out) = run_with(&f, &mut session, &Keys::default(), BTreeMap::new(), &clock);
    assert!(
        stopper.join().unwrap(),
        "host never reached awaiting input: {out}"
    );
    assert_eq!(exit, HostExit::Stopped, "{out}");
    assert_eq!(exit.code(), 3);
    let log = session.log();
    assert_eq!(log.prompts.len(), 2);
    assert_eq!(log.prompts[1], "also add tests");
    assert_eq!(log.interrupts, 1);
    assert!(log.closed);
    assert_eq!(read_status(&f.job).unwrap().state, AgentState::Stopped);
}

fn message(f: &Fixture, text: &str) {
    control::enqueue(
        &f.job,
        &ControlCommand::Message {
            text: text.to_string(),
        },
    )
    .unwrap();
}

fn turn_result(subtype: &str, is_error: bool, cost: f64) -> AgentEvent {
    AgentEvent::Result {
        session_id: "7f3c0000-0000-4000-8000-000000000001".to_string(),
        subtype: subtype.to_string(),
        is_error,
        num_turns: 1,
        cost_usd: Some(cost),
        input_tokens: Some(10),
        output_tokens: Some(5),
    }
}

#[test]
fn a_message_queued_behind_the_turn_is_not_dropped() {
    let f = fixture();
    message(&f, "one more thing");
    let mut session = FakeSession::new(vec![
        init(None),
        turn_result("success", false, 0.10),
        init(None),
        AgentEvent::AssistantText("did the extra thing".to_string()),
        turn_result("success", false, 0.15),
    ]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert!(out.contains("did the extra thing"), "{out}");
    let status = read_status(&f.job).unwrap();
    assert_eq!(
        status.cost_usd,
        Some(0.15),
        "cost is cumulative per session"
    );
    assert_eq!(status.turns, 2);
    let events = std::fs::read_to_string(f.store.root.join("events.jsonl")).unwrap();
    assert_eq!(
        events.matches("\"phase\":\"started\"").count(),
        1,
        "{events}"
    );
}

#[test]
fn a_message_folded_into_the_turn_still_completes() {
    let f = fixture();
    message(&f, "also this");
    let mut session =
        FakeSession::new(vec![init(None), turn_result("success", false, 0.1)]).hold_open();
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(500),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
}

#[test]
fn workers_deny_permission_prompts_and_ignore_decisions() {
    let f = fixture();
    control::enqueue(
        &f.job,
        &ControlCommand::Permission {
            request_id: "3f1c0000-0000-4000-8000-000000000009".to_string(),
            decision: Decision::AllowOnce,
            actor: "web:alice".to_string(),
        },
    )
    .unwrap();
    let mut session = FakeSession::new(vec![
        init(None),
        AgentEvent::PermissionRequest {
            request_id: "cli-1".to_string(),
            tool: "Bash".to_string(),
            input: serde_json::json!({"command": "curl x"}),
        },
        turn_result("success", false, 0.1),
    ]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
    let replies = session.log().replies;
    assert_eq!(replies.len(), 1);
    assert!(matches!(replies[0].1, PermissionReply::Deny { .. }));
}

#[test]
fn a_finished_host_leaves_no_queued_commands_behind() {
    let f = fixture();
    control::enqueue(&f.job, &ControlCommand::Stop).unwrap();
    message(&f, "for the old run only");
    let mut session = FakeSession::new(vec![init(None)]).hold_open();
    let (exit, _) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Stopped);
    assert!(control::drain(&f.job).is_empty());
}

#[test]
fn time_limit_interrupts_then_stops() {
    let f = fixture();
    let mut cfg = f.config.clone();
    cfg.time_limit_secs = 2;
    write_host_config(&f.job, &cfg).unwrap();
    let mut session = FakeSession::new(vec![init(None)]).hold_open();
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(500),
    );
    assert_eq!(exit, HostExit::Stopped, "{out}");
    assert_eq!(session.log().interrupts, 1);
    assert!(
        read_status(&f.job)
            .unwrap()
            .error
            .unwrap()
            .contains("time limit")
    );
}

#[test]
fn status_staleness_and_transcript_rotation() {
    let mut s = AgentStatus::new("sonnet", Default::default(), 100.0);
    s.state = AgentState::Running;
    assert!(!s.is_stale(110.0));
    assert!(s.is_stale(130.0));
    s.state = AgentState::Completed;
    assert!(!s.is_stale(1_000.0));

    let tmp = TempDir::new();
    let path = tmp.path().join(TRANSCRIPT_FILE);
    for i in 0..10 {
        append_transcript(&path, &format!("{{\"n\":{i}}}"), 40).unwrap();
    }
    assert!(std::fs::metadata(&path).unwrap().len() <= 40);
    assert!(path.with_extension("1.jsonl").exists());
    assert!(
        !tmp.path().join("transcript.1.1.jsonl").exists(),
        "rotates only once"
    );
}

#[test]
fn rendered_text_is_sanitized_and_redacted() {
    let f = fixture();
    let mut session = FakeSession::new(vec![
        init(None),
        AgentEvent::AssistantText(format!("\u{1b}]0;pwn\u{7}key is {KEY}")),
        result_ok(),
    ]);
    let (_, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(10),
    );
    assert!(!out.contains('\u{1b}'), "{out:?}");
    assert!(!out.contains(KEY), "{out}");
    let transcript = std::fs::read_to_string(f.job.join(TRANSCRIPT_FILE)).unwrap();
    assert!(!transcript.contains(KEY));
}

fn result_with_cost(cost: f64) -> AgentEvent {
    match result_ok() {
        AgentEvent::Result {
            session_id,
            subtype,
            is_error,
            num_turns,
            input_tokens,
            output_tokens,
            ..
        } => AgentEvent::Result {
            session_id,
            subtype,
            is_error,
            num_turns,
            cost_usd: Some(cost),
            input_tokens,
            output_tokens,
        },
        other => other,
    }
}

fn queue_message(f: &Fixture, text: &str) {
    control::enqueue(
        &f.job,
        &ControlCommand::Message {
            text: text.to_string(),
        },
    )
    .unwrap();
}

#[test]
fn a_message_queued_behind_the_current_turn_gets_its_own_turn() {
    let f = fixture();
    queue_message(&f, "also add tests");
    let mut session = FakeSession::with_steps(vec![
        Some(init(None)),
        Some(result_with_cost(0.84)),
        None,
        Some(init(None)),
        Some(AgentEvent::AssistantText("adding tests".to_string())),
        Some(result_with_cost(1.10)),
    ]);
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(100),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert!(out.contains("adding tests"), "{out}");
    let status = read_status(&f.job).unwrap();
    assert_eq!(status.state, AgentState::Completed);
    assert_eq!(
        status.cost_usd,
        Some(1.10),
        "the CLI reports a running total, not a per-turn price"
    );
    assert_eq!(status.turns, 24);
    let events = std::fs::read_to_string(f.store.root.join("events.jsonl")).unwrap();
    assert_eq!(
        events.matches("\"phase\":\"started\"").count(),
        1,
        "init repeats every turn but the session starts once: {events}"
    );
}

#[test]
fn a_message_folded_into_the_turn_still_ends_the_session() {
    let f = fixture();
    queue_message(&f, "also add tests");
    let mut session = FakeSession::new(vec![init(None), result_ok()]).hold_open();
    let (exit, out) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        BTreeMap::new(),
        &StepClock::new(500),
    );
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert_eq!(read_status(&f.job).unwrap().state, AgentState::Completed);
}

#[test]
fn an_interrupt_with_no_turn_running_does_not_taint_the_next_turn() {
    let f = fixture();
    control::enqueue(&f.job, &ControlCommand::Interrupt).unwrap();
    let mut steps = vec![Some(init(None)), Some(result_ok())];
    steps.extend(std::iter::repeat_n(None, 200));
    steps.push(Some(result_ok()));
    let mut session = FakeSession::with_steps(steps);
    let log = session.shared_log();
    let job = f.job.clone();
    let driver = std::thread::spawn(move || {
        for _ in 0..200 {
            if read_status(&job).is_some_and(|s| s.state == AgentState::AwaitingInput) {
                control::enqueue(&job, &ControlCommand::Interrupt).unwrap();
                control::enqueue(
                    &job,
                    &ControlCommand::Message {
                        text: "carry on".to_string(),
                    },
                )
                .unwrap();
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    });
    let clock = SystemClock::default();
    let (exit, out) = run_with(&f, &mut session, &Keys::default(), BTreeMap::new(), &clock);
    assert!(driver.join().unwrap(), "never awaited input: {out}");
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert_eq!(log.lock().unwrap().interrupts, 1, "{out}");
}

#[test]
fn a_finished_host_discards_what_is_still_queued() {
    let f = fixture();
    control::enqueue(&f.job, &ControlCommand::Stop).unwrap();
    queue_message(&f, "for the old session");
    let mut leaked = BTreeMap::new();
    leaked.insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    let mut session = FakeSession::new(vec![]);
    let (exit, _) = run_with(
        &f,
        &mut session,
        &Keys::default(),
        leaked,
        &StepClock::new(10),
    );
    assert_eq!(exit, HostExit::Failed);
    assert!(control::drain(&f.job).is_empty());
}

struct MessageAfterFirstResult {
    inner: FakeSession,
    job: PathBuf,
    sent: bool,
}

impl AgentSession for MessageAfterFirstResult {
    fn start(&mut self, config: &SessionConfig, prompt: &str) -> Result<(), SdkError> {
        self.inner.start(config, prompt)
    }
    fn send(&mut self, text: &str) -> Result<(), SdkError> {
        self.inner.send(text)
    }
    fn next_event(&mut self, timeout: Duration) -> Result<Option<AgentEvent>, SdkError> {
        let event = self.inner.next_event(timeout)?;
        if !self.sent && matches!(event, Some(AgentEvent::Result { .. })) {
            self.sent = true;
            control::enqueue(
                &self.job,
                &ControlCommand::Message {
                    text: "one more".to_string(),
                },
            )
            .unwrap();
        }
        Ok(event)
    }
    fn respond_permission(
        &mut self,
        request_id: &str,
        reply: PermissionReply,
    ) -> Result<(), SdkError> {
        self.inner.respond_permission(request_id, reply)
    }

    fn interrupt(&mut self) -> Result<(), SdkError> {
        self.inner.interrupt()
    }
    fn close(&mut self) -> Result<(), SdkError> {
        self.inner.close()
    }
}

#[test]
fn a_message_sent_while_waiting_for_a_queued_turn_gets_one_too() {
    let f = fixture();
    queue_message(&f, "also add tests");
    let mut steps = vec![Some(init(None)), Some(result_with_cost(0.84))];
    steps.extend(std::iter::repeat_n(None, 12));
    steps.push(Some(AgentEvent::AssistantText("one more done".to_string())));
    steps.push(Some(result_with_cost(1.10)));
    let mut session = MessageAfterFirstResult {
        inner: FakeSession::with_steps(steps),
        job: f.job.clone(),
        sent: false,
    };
    let clock = StepClock::new(500);
    let mut out = Vec::new();
    let exit = run(
        &f.store,
        &f.ws,
        &f.job,
        &mut HostDeps {
            session: &mut session,
            lookup: &Keys::default(),
            host_env: BTreeMap::new(),
            out: &mut out,
            clock: &clock,
            poll: Duration::from_millis(5),
        },
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(exit, HostExit::Completed, "{out}");
    assert!(out.contains("one more done"), "{out}");
    assert_eq!(read_status(&f.job).unwrap().cost_usd, Some(1.10));
}

#[test]
fn queuing_reports_success_when_the_host_takes_the_command_at_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let f = fixture();
    let done = AtomicBool::new(false);
    let failures: Vec<String> = std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    control::clear(&f.job);
                }
            });
        }
        let failures = (0..300)
            .filter_map(|_| {
                loop {
                    match control::enqueue(&f.job, &ControlCommand::Interrupt) {
                        Err(control::ControlError::Full) => std::thread::yield_now(),
                        other => break other.err(),
                    }
                }
            })
            .map(|e| e.to_string())
            .collect();
        done.store(true, Ordering::Relaxed);
        failures
    });
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn workers_say_so_when_auto_mode_is_unavailable() {
    let run = |mode: &str| {
        let f = fixture();
        let mut first = init(None);
        if let AgentEvent::Init {
            permission_mode, ..
        } = &mut first
        {
            *permission_mode = Some(mode.to_string());
        }
        let mut session = FakeSession::new(vec![first, result_ok()]);
        let (exit, out) = run_with(
            &f,
            &mut session,
            &Keys::default(),
            BTreeMap::new(),
            &StepClock::new(10),
        );
        assert_eq!(exit, HostExit::Completed, "{out}");
        out
    };
    assert!(run("default").contains("auto mode is not available"));
    assert!(!run("auto").contains("auto mode is not available"));
}
