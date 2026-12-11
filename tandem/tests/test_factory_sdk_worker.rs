mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use common::TempDir;
use tandem::adapters::base::ToolFlag;
use tandem::factory::sdk::control::{self, ControlCommand};
use tandem::factory::sdk::host::{HOST_FILE, HostConfig};
use tandem::factory::sdk::status::{AgentState, AgentStatus, write_status};
use tandem::factory::worker::{
    RUNTIME_INTERACTIVE, RUNTIME_SDK, WorkerAssignment, WorkerLaunchSpec, job_runtime, launch,
};
use tandem::tmux::client::{Result as TmuxCmdResult, TmuxClient, TmuxRunner};

#[derive(Default, Clone)]
struct Recorder(Arc<Mutex<Vec<Vec<String>>>>);

impl TmuxRunner for Recorder {
    fn run(&self, argv: &[String]) -> TmuxCmdResult {
        self.0.lock().unwrap().push(argv.to_vec());
        let out = if argv.iter().any(|a| a == "new-window") {
            "%41\n".to_string()
        } else if argv.iter().any(|a| a == "#{@tandem_kind}\t#{@tandem_run}") {
            "factory-worker\tr-abcd1234\n".to_string()
        } else {
            String::new()
        };
        TmuxCmdResult {
            code: 0,
            out,
            err: String::new(),
        }
    }
}

struct Setup {
    _tmp: TempDir,
    ws: PathBuf,
    job: PathBuf,
    worktree: PathBuf,
}

fn setup() -> Setup {
    let tmp = TempDir::new();
    let ws = tmp.path().canonicalize().unwrap();
    let worktree = ws.join("worktrees").join("r-abcd1234");
    std::fs::create_dir_all(&worktree).unwrap();
    let job = ws.join(".agent-workspace/factory/runs/r-abcd1234/jobs/r-abcd1234.develop.1");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("prompt.md"), "# Prompt\n").unwrap();
    Setup {
        _tmp: tmp,
        ws,
        job,
        worktree,
    }
}

fn spec(s: &Setup, cli: &str, model: &str) -> WorkerLaunchSpec {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    env.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-should-not-pass".to_string(),
    );
    WorkerLaunchSpec {
        run_id: "r-abcd1234".to_string(),
        stage: "develop".to_string(),
        attempt: 1,
        job_dir: s.job.clone(),
        prompt_file: s.job.join("prompt.md"),
        result_path: s.job.join("result.json"),
        worktree_path: s.worktree.clone(),
        assignment: WorkerAssignment {
            cli: cli.to_string(),
            model: model.to_string(),
            read_only: cli == "claude",
            tools: if cli == "claude" {
                vec![
                    ToolFlag::Allow("Read".to_string()),
                    ToolFlag::Disallow("Bash".to_string()),
                ]
            } else {
                vec![]
            },
            agent: "implementer".to_string(),
            role: "senior-backend-dev".to_string(),
        },
        env,
        time_limit_secs: 900,
    }
}

fn new_window(rec: &Recorder) -> Vec<String> {
    rec.0
        .lock()
        .unwrap()
        .iter()
        .find(|a| a.iter().any(|x| x == "new-window"))
        .cloned()
        .unwrap()
}

#[test]
fn claude_worker_launches_agent_host_with_validated_host_json() {
    let s = setup();
    tandem::selfexec::set_self_binary("/opt/tandem/bin/tandem");
    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    launch(&tmux, &spec(&s, "claude", "claude-sonnet-4-6")).unwrap();

    let argv = new_window(&rec);
    let tail: Vec<&str> = argv
        .iter()
        .rev()
        .take(5)
        .rev()
        .map(String::as_str)
        .collect();
    assert_eq!(
        tail,
        [
            "/opt/tandem/bin/tandem",
            "factory",
            "agent-host",
            "--job",
            s.job.to_str().unwrap()
        ]
    );
    for forbidden in [
        "--print",
        "-p",
        "--output-format",
        "--permission-mode",
        "claude",
    ] {
        assert!(
            !argv.iter().any(|a| a == forbidden),
            "{forbidden} in {argv:?}"
        );
    }
    assert!(
        !argv.iter().any(|a| a.contains("sk-ant")),
        "no key on argv: {argv:?}"
    );
    assert!(argv.contains(&"TANDEM_RUNTIME=sdk".to_string()), "{argv:?}");
    assert!(
        argv.contains(&format!("TANDEM_WORKSPACE={}", s.ws.display())),
        "{argv:?}"
    );

    let options: Vec<Vec<String>> = rec.0.lock().unwrap().clone();
    assert!(
        options
            .iter()
            .any(|a| a.ends_with(&["@tandem_runtime".to_string(), "sdk".to_string()]))
    );

    let raw = std::fs::read_to_string(s.job.join(HOST_FILE)).unwrap();
    let host: HostConfig = serde_json::from_str(&raw).unwrap();
    assert_eq!(host.model, "claude-sonnet-4-6");
    assert!(host.read_only);
    assert_eq!(
        host.permission(),
        tandem::factory::sdk::PermissionPolicy::Auto,
        "every stage runs in auto mode"
    );
    assert_eq!(host.allowed_tools, ["Read"]);
    assert_eq!(
        host.disallowed(),
        ["Bash", "Edit(./**)"],
        "read-only stages cannot edit their worktree"
    );
    assert_eq!(host.time_limit_secs, 900);
    assert!(!raw.contains("sk-ant"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(s.job.join(HOST_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(job_runtime(&s.job), RUNTIME_SDK);
    assert!(
        s.worktree.join(".claude/settings.local.json").is_file(),
        "stop hook kept"
    );
}

#[test]
fn claude_relaunch_resumes_the_previous_sdk_session() {
    let s = setup();
    let mut status = AgentStatus::new("sonnet", Default::default(), 1.0);
    status.state = AgentState::Stopped;
    status.session_id = Some("7f3c0000-0000-4000-8000-000000000001".to_string());
    write_status(&s.job, &status).unwrap();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(Recorder::default()));
    launch(&tmux, &spec(&s, "claude", "sonnet")).unwrap();
    let host: HostConfig =
        serde_json::from_str(&std::fs::read_to_string(s.job.join(HOST_FILE)).unwrap()).unwrap();
    assert_eq!(
        host.resume_session_id.as_deref(),
        Some("7f3c0000-0000-4000-8000-000000000001")
    );

    status.session_id = Some("--dangerously-skip-permissions".to_string());
    write_status(&s.job, &status).unwrap();
    launch(&tmux, &spec(&s, "claude", "sonnet")).unwrap();
    let host: HostConfig =
        serde_json::from_str(&std::fs::read_to_string(s.job.join(HOST_FILE)).unwrap()).unwrap();
    assert_eq!(
        host.resume_session_id, None,
        "a tampered session id is never resumed"
    );
}

#[test]
fn claude_launch_rejects_injected_model_before_tmux() {
    let s = setup();
    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    assert!(launch(&tmux, &spec(&s, "claude", "--dangerously-skip-permissions")).is_err());
    assert!(
        rec.0
            .lock()
            .unwrap()
            .iter()
            .all(|a| !a.iter().any(|x| x == "new-window"))
    );
    assert!(!s.job.join(HOST_FILE).exists());
}

#[test]
fn opencode_worker_keeps_its_interactive_pane() {
    let s = setup();
    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    launch(&tmux, &spec(&s, "opencode", "anthropic/claude-sonnet-4-6")).unwrap();
    let argv = new_window(&rec);
    assert!(argv.iter().any(|a| a == "opencode"), "{argv:?}");
    assert!(!argv.iter().any(|a| a == "agent-host"), "{argv:?}");
    assert!(!s.job.join(HOST_FILE).exists());
    assert_eq!(job_runtime(&s.job), RUNTIME_INTERACTIVE);
}

#[test]
fn sdk_status_usage_feeds_job_usage() {
    let mut status = AgentStatus::new("sonnet", Default::default(), 1.0);
    assert!(status.usage().is_none());
    status.cost_usd = Some(0.5);
    status.input_tokens = Some(10);
    let usage = status.usage().unwrap();
    assert_eq!(usage.cost_usd, Some(0.5));
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, None);
}

#[test]
fn interrupt_is_sdk_only_and_queues_a_control_command() {
    let s = setup();
    let store = tandem::factory::store::FactoryStore::new(&s.ws);
    store.ensure().unwrap();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(Recorder::default()));
    launch(&tmux, &spec(&s, "opencode", "anthropic/claude-sonnet-4-6")).unwrap();
    let err = tandem::factory::team::interrupt_agent(
        &store,
        "r-abcd1234",
        "r-abcd1234.develop.1",
        &common::factory_fixture::user_actor(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("interactive pane"), "{err}");

    launch(&tmux, &spec(&s, "claude", "sonnet")).unwrap();
    tandem::factory::team::interrupt_agent(
        &store,
        "r-abcd1234",
        "r-abcd1234.develop.1",
        &common::factory_fixture::user_actor(),
    )
    .unwrap();
    assert_eq!(control::drain(&s.job), vec![ControlCommand::Interrupt]);
    let events = std::fs::read_to_string(store.root.join("events.jsonl")).unwrap();
    let ev = events
        .lines()
        .find(|l| l.contains("\"agent.control\""))
        .expect("interrupt is audited");
    assert!(ev.contains("\"action\":\"interrupt\""), "{ev}");
    assert!(ev.contains("\"job\":\"r-abcd1234.develop.1\""), "{ev}");
    assert!(ev.contains("\"kind\":\"user\""), "{ev}");
}

#[test]
fn sdk_message_goes_to_inbox_and_stop_is_sent_before_kill() {
    let s = setup();
    let store = tandem::factory::store::FactoryStore::new(&s.ws);
    store.ensure().unwrap();
    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    launch(&tmux, &spec(&s, "claude", "sonnet")).unwrap();
    std::fs::write(s.job.join("pane_id"), "%41\n").unwrap();
    let msg = s.ws.join("msg.txt");
    std::fs::write(&msg, "please rerun the tests").unwrap();
    rec.0.lock().unwrap().clear();

    let actor = common::factory_fixture::user_actor();
    let job = "r-abcd1234.develop.1";
    tandem::factory::team::send_agent_message(&store, &tmux, "r-abcd1234", job, &msg, &actor)
        .unwrap();
    assert!(
        !rec.0.lock().unwrap().iter().any(|a| a
            .iter()
            .any(|x| x == "load-buffer" || x == "paste-buffer" || x == "send-keys")),
        "SDK messages never go through the pane"
    );
    assert_eq!(
        control::drain(&s.job),
        vec![ControlCommand::Message {
            text: "please rerun the tests".to_string()
        }]
    );

    tandem::factory::team::terminate_agent(&store, &tmux, "r-abcd1234", job, job, &actor).unwrap();
    assert_eq!(control::drain(&s.job), vec![ControlCommand::Stop]);
    assert!(
        rec.0
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.iter().any(|x| x == "kill-pane")),
        "pane is killed after the stop request"
    );
    let events = std::fs::read_to_string(store.root.join("events.jsonl")).unwrap();
    let actions: Vec<&str> = events
        .lines()
        .filter(|l| l.contains("\"agent.control\""))
        .collect();
    assert_eq!(actions.len(), 2, "{events}");
    assert!(
        actions[0].contains("\"action\":\"message\""),
        "{}",
        actions[0]
    );
    assert!(actions[0].contains("\"chars\":22"), "{}", actions[0]);
    assert!(!actions[0].contains("rerun"), "message text is not logged");
    assert!(actions[1].contains("\"action\":\"stop\""), "{}", actions[1]);
}

struct LivePane;

impl TmuxRunner for LivePane {
    fn run(&self, argv: &[String]) -> TmuxCmdResult {
        let out = if argv.iter().any(|a| a == "list-panes") {
            "%41\tmain\tfactory-worker\tworker\t1\tdevelop·1\t0\t\t\n".to_string()
        } else {
            String::new()
        };
        TmuxCmdResult {
            code: 0,
            out,
            err: String::new(),
        }
    }
}

#[test]
fn sdk_watch_waits_for_the_host_to_record_usage_after_result() {
    use tandem::factory::sdk::status::read_status;
    let current_time = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    };
    use tandem::factory::worker::{LaunchedWorker, WorkerWatchOutcome, watch_with_interval};

    let s = setup();
    std::fs::write(s.job.join("runtime"), "sdk\n").unwrap();
    let mut status = AgentStatus::new("sonnet", Default::default(), current_time());
    status.state = AgentState::Running;
    write_status(&s.job, &status).unwrap();
    std::fs::write(
        s.job.join("result.json"),
        r#"{"status":"succeeded","summary":"done","files_changed":[],"artifacts":[]}"#,
    )
    .unwrap();

    let job = s.job.clone();
    let host = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        status.state = AgentState::Completed;
        status.cost_usd = Some(0.12);
        status.updated_at = current_time();
        write_status(&job, &status).unwrap();
    });
    let worker = LaunchedWorker {
        pane_id: "%41".to_string(),
        run_id: "r-abcd1234".to_string(),
        stage: "develop".to_string(),
        attempt: 1,
        cli: "claude".to_string(),
        model: "sonnet".to_string(),
        job_dir: s.job.clone(),
        result_path: s.job.join("result.json"),
        time_limit_secs: 60,
    };
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(LivePane));
    let outcome = watch_with_interval(
        &tmux,
        &worker,
        &|| false,
        std::time::Duration::from_millis(5),
    )
    .unwrap();
    let seen = read_status(&s.job).unwrap();
    host.join().unwrap();

    assert!(
        matches!(outcome, WorkerWatchOutcome::Completed(_)),
        "{outcome:?}"
    );
    assert_eq!(
        seen.state,
        AgentState::Completed,
        "watch returned before the host finished"
    );
    assert_eq!(seen.cost_usd, Some(0.12));
}

#[test]
fn agent_host_keeps_the_coverage_profile_path_but_cli_workers_do_not() {
    let s = setup();
    tandem::selfexec::set_self_binary("/opt/tandem/bin/tandem");
    let profile = "LLVM_PROFILE_FILE=/ci/target/tandem-%p-%m.profraw";

    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    let mut claude = spec(&s, "claude", "claude-sonnet-4-6");
    claude.env.insert(
        "LLVM_PROFILE_FILE".to_string(),
        "/ci/target/tandem-%p-%m.profraw".to_string(),
    );
    launch(&tmux, &claude).unwrap();
    let argv = new_window(&rec);
    assert!(argv.iter().any(|a| a == profile), "{argv:?}");
    assert!(!argv.iter().any(|a| a.contains("sk-ant-")), "{argv:?}");

    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    let mut opencode = spec(&s, "opencode", "anthropic/claude-sonnet-4-6");
    opencode.env.insert(
        "LLVM_PROFILE_FILE".to_string(),
        "/ci/target/tandem-%p-%m.profraw".to_string(),
    );
    launch(&tmux, &opencode).unwrap();
    let argv = new_window(&rec);
    assert!(
        !argv.iter().any(|a| a.starts_with("LLVM_PROFILE_FILE=")),
        "{argv:?}"
    );
}

#[test]
fn commands_are_refused_once_the_agent_host_is_gone() {
    let s = setup();
    let store = tandem::factory::store::FactoryStore::new(&s.ws);
    store.ensure().unwrap();
    let rec = Recorder::default();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(rec.clone()));
    launch(&tmux, &spec(&s, "claude", "sonnet")).unwrap();
    std::fs::write(s.job.join("pane_id"), "%41\n").unwrap();
    let msg = s.ws.join("msg.txt");
    std::fs::write(&msg, "too late").unwrap();
    let actor = common::factory_fixture::user_actor();
    let job = "r-abcd1234.develop.1";

    let mut finished = AgentStatus::new("sonnet", Default::default(), 1.0);
    finished.state = AgentState::Completed;
    let mut silent = AgentStatus::new("sonnet", Default::default(), 1.0);
    silent.state = AgentState::Running;
    for status in [&finished, &silent] {
        write_status(&s.job, status).unwrap();
        let sent = tandem::factory::team::send_agent_message(
            &store,
            &tmux,
            "r-abcd1234",
            job,
            &msg,
            &actor,
        )
        .unwrap_err();
        assert!(sent.to_string().contains("relaunch"), "{sent}");
        let stopped =
            tandem::factory::team::interrupt_agent(&store, "r-abcd1234", job, &actor).unwrap_err();
        assert!(stopped.to_string().contains("relaunch"), "{stopped}");
        assert!(control::drain(&s.job).is_empty());
    }

    write_status(&s.job, &finished).unwrap();
    tandem::factory::team::terminate_agent(&store, &tmux, "r-abcd1234", job, job, &actor).unwrap();
    assert!(control::drain(&s.job).is_empty(), "nothing left to stop");
    let events = std::fs::read_to_string(store.root.join("events.jsonl")).unwrap_or_default();
    assert!(
        !events.contains("\"agent.control\""),
        "nothing was delivered, so nothing is audited: {events}"
    );
}

#[test]
fn launching_discards_commands_meant_for_the_previous_session() {
    let s = setup();
    let tmux = TmuxClient::with_runner("sock", None, Arc::new(Recorder::default()));
    control::enqueue(&s.job, &ControlCommand::Stop).unwrap();
    launch(&tmux, &spec(&s, "claude", "sonnet")).unwrap();
    assert!(control::drain(&s.job).is_empty());
}
