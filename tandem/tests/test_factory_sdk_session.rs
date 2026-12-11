mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use tandem::factory::sdk::claude_sdk::ClaudeSdkSession;
use tandem::factory::sdk::fake::FakeSession;
use tandem::factory::sdk::{
    AgentEvent, AgentSession, PermissionPolicy, PermissionReply, SdkError, SessionConfig,
    normalize_json,
};

fn config(cwd: &Path) -> SessionConfig {
    SessionConfig::new(cwd.to_path_buf(), "claude-sonnet-4-6")
}

#[test]
fn session_config_sets_bounds() {
    let dir = tempdir();
    let cfg = config(&dir);
    assert_eq!(cfg.max_turns, 200);
    assert_eq!(cfg.max_buffer_bytes, 4 * 1024 * 1024);
    assert_eq!(cfg.permission, PermissionPolicy::Default);
    cfg.validate().unwrap();

    let mut zero = config(&dir);
    zero.max_turns = 0;
    assert!(matches!(zero.validate(), Err(SdkError::InvalidConfig(_))));
    let mut huge = config(&dir);
    huge.max_turns = 1001;
    assert!(huge.validate().is_err());
    let mut buf = config(&dir);
    buf.max_buffer_bytes = 64 * 1024 * 1024 + 1;
    assert!(buf.validate().is_err());
    let mut bad_model = config(&dir);
    bad_model.model = "--dangerously-skip-permissions".to_string();
    assert!(bad_model.validate().is_err());
    let mut bad_resume = config(&dir);
    bad_resume.resume_session_id = Some("../../etc".to_string());
    assert!(bad_resume.validate().is_err());
    for name in [
        "PATH",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "NODE_OPTIONS",
        "TANDEM_ROLE",
        "CLAUDE_CODE_USE_BEDROCK",
    ] {
        let mut bad_env = config(&dir);
        bad_env.env.insert(name.to_string(), "x".to_string());
        assert!(bad_env.validate().is_err(), "{name}");
    }
    let mut missing_cwd = config(&dir);
    missing_cwd.cwd = dir.join("missing");
    assert!(missing_cwd.validate().is_err());
}

#[test]
fn session_config_rejects_bypass_permissions() {
    assert_eq!(
        PermissionPolicy::parse("default"),
        Some(PermissionPolicy::Default)
    );
    assert_eq!(
        PermissionPolicy::parse("acceptEdits"),
        Some(PermissionPolicy::AcceptEdits)
    );
    assert_eq!(
        PermissionPolicy::parse("auto"),
        Some(PermissionPolicy::Auto)
    );
    assert_eq!(PermissionPolicy::Auto.as_str(), "auto");
    assert_eq!(
        PermissionPolicy::parse("plan"),
        Some(PermissionPolicy::Plan)
    );
    assert_eq!(PermissionPolicy::parse("bypassPermissions"), None);
    assert_eq!(PermissionPolicy::parse("dontAsk"), None);
}

#[test]
fn session_config_debug_redacts_env() {
    let dir = tempdir();
    let mut cfg = config(&dir);
    cfg.env.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-secret-value".to_string(),
    );
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("sk-ant-secret-value"), "{dbg}");
    assert!(dbg.contains("ANTHROPIC_API_KEY"), "{dbg}");
}

#[test]
fn normalizes_init_result_and_tool_events() {
    let init = normalize_json(&json!({
        "type": "system", "subtype": "init", "session_id": "7f3c2a10-0000-4000-8000-000000000001",
        "model": "claude-sonnet-4-6", "apiKeySource": "ANTHROPIC_API_KEY", "tools": ["Read"],
        "permissionMode": "auto"
    }));
    assert_eq!(
        init,
        vec![AgentEvent::Init {
            session_id: "7f3c2a10-0000-4000-8000-000000000001".to_string(),
            model: Some("claude-sonnet-4-6".to_string()),
            api_key_source: Some("ANTHROPIC_API_KEY".to_string()),
            permission_mode: Some("auto".to_string()),
        }]
    );

    let assistant = normalize_json(&json!({
        "type": "assistant",
        "message": {"model": "claude-sonnet-4-6", "content": [
            {"type": "text", "text": "Reading files."},
            {"type": "tool_use", "id": "tu_1", "name": "Edit", "input": {"file_path": "src/lib.rs", "old_string": "a", "new_string": "b"}},
            {"type": "thinking", "thinking": "hidden"}
        ]}
    }));
    assert_eq!(
        assistant,
        vec![
            AgentEvent::AssistantText("Reading files.".to_string()),
            AgentEvent::ToolUse {
                name: "Edit".to_string(),
                summary: "src/lib.rs".to_string(),
            },
        ]
    );

    let result = normalize_json(&json!({
        "type": "result", "subtype": "success", "duration_ms": 10, "duration_api_ms": 8,
        "is_error": false, "num_turns": 12, "session_id": "7f3c2a10-0000-4000-8000-000000000001",
        "total_cost_usd": 0.84, "usage": {"input_tokens": 41000, "output_tokens": 6000,
        "cache_read_input_tokens": 1000}
    }));
    assert_eq!(
        result,
        vec![AgentEvent::Result {
            session_id: "7f3c2a10-0000-4000-8000-000000000001".to_string(),
            subtype: "success".to_string(),
            is_error: false,
            num_turns: 12,
            cost_usd: Some(0.84),
            input_tokens: Some(42000),
            output_tokens: Some(6000),
        }]
    );
}

#[test]
fn unknown_message_variant_is_tolerated() {
    assert_eq!(
        normalize_json(&json!({"type": "rate_limit_event", "x": 1})),
        vec![AgentEvent::Other {
            kind: "rate_limit_event".to_string()
        }]
    );
    assert_eq!(
        normalize_json(&json!("not an object")),
        vec![AgentEvent::Other {
            kind: "unknown".to_string()
        }]
    );
    let long_tool = normalize_json(&json!({
        "type": "assistant",
        "message": {"content": [{"type": "tool_use", "name": "Bash",
            "input": {"command": "x".repeat(500)}}]}
    }));
    match &long_tool[0] {
        AgentEvent::ToolUse { name, summary } => {
            assert_eq!(name, "Bash");
            assert!(summary.chars().count() <= 120, "{summary}");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn fake_session_replays_script() {
    let dir = tempdir();
    let mut fake = FakeSession::new(vec![
        AgentEvent::AssistantText("hi".to_string()),
        AgentEvent::Other {
            kind: "x".to_string(),
        },
    ]);
    fake.start(&config(&dir), "do it").unwrap();
    fake.send("more").unwrap();
    fake.interrupt().unwrap();
    assert_eq!(
        fake.next_event(Duration::from_millis(1)).unwrap(),
        Some(AgentEvent::AssistantText("hi".to_string()))
    );
    assert!(fake.next_event(Duration::from_millis(1)).unwrap().is_some());
    assert!(matches!(
        fake.next_event(Duration::from_millis(1)),
        Err(SdkError::Closed)
    ));
    let log = fake.log();
    assert_eq!(log.prompts, vec!["do it".to_string(), "more".to_string()]);
    assert_eq!(log.interrupts, 1);
    fake.close().unwrap();
    assert!(fake.log().closed);
}

#[test]
fn claude_sdk_session_against_stub_cli() {
    let dir = tempdir();
    let stub = write_stub(&dir);
    let mut cfg = config(&dir);
    cfg.cli_path = Some(stub);
    cfg.env
        .insert("STUB_MARK".to_string(), "from-config".to_string());
    let mut session = ClaudeSdkSession::new();
    session.start(&cfg, "hello").unwrap();

    let mut events = Vec::new();
    loop {
        match session.next_event(Duration::from_secs(10)) {
            Ok(Some(ev)) => {
                let done = matches!(ev, AgentEvent::Result { .. });
                events.push(ev);
                if done {
                    break;
                }
            }
            Ok(None) => panic!("timed out; got {events:?}"),
            Err(e) => panic!("error {e}; got {events:?}"),
        }
    }
    session.close().unwrap();

    assert!(matches!(
        &events[0],
        AgentEvent::Init { session_id, api_key_source, .. }
            if session_id == "11111111-2222-4333-8444-555555555555"
                && api_key_source.as_deref() == Some("none")
    ));
    assert!(events.contains(&AgentEvent::AssistantText("echo: from-config".to_string())));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Other { kind } if kind == "rate_limit_event"))
    );
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Result { cost_usd: Some(c), .. }) if (*c - 0.01).abs() < 1e-9
    ));
    let argv = fs::read_to_string(dir.join("argv.log")).unwrap();
    assert!(argv.contains("--model claude-sonnet-4-6"), "{argv}");
    assert!(argv.contains("--max-turns 200"), "{argv}");
    assert!(argv.contains("--setting-sources project,user"), "{argv}");
    assert!(argv.contains("--input-format stream-json"), "{argv}");
    assert!(argv.contains("--output-format stream-json"), "{argv}");
    assert!(argv.contains("--permission-mode default"), "{argv}");
    assert!(!argv.contains("bypassPermissions"), "{argv}");
    assert!(!argv.contains("--permission-prompt-tool"), "{argv}");
    assert!(!argv.contains("--system-prompt"), "{argv}");
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn next_matching(session: &mut ClaudeSdkSession, want: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        match session.next_event(Duration::from_millis(200)) {
            Ok(Some(ev)) if want(&ev) => return ev,
            Ok(_) => {}
            Err(e) => panic!("session error: {e}"),
        }
    }
    panic!("expected event never arrived");
}

#[test]
fn permission_request_is_surfaced_and_the_reply_reaches_the_cli() {
    let dir = tempdir();
    let log = dir.join("stdin.log");
    let argv = dir.join("argv.log");
    let stub = script(
        &dir,
        "claude-perm",
        &format!(
            r#"echo "$@" > '{argv}'
read -r line; printf '%s\n' "$line" >> '{log}'
printf '%s\n' '{{"type":"control_request","request_id":"cli-1","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"touch x"}}}}}}'
read -r line; printf '%s\n' "$line" >> '{log}'
printf '%s\n' '{{"type":"control_request","request_id":"cli-2","request":{{"subtype":"hook_callback"}}}}'
read -r line; printf '%s\n' "$line" >> '{log}'
while read -r line; do :; done
"#,
            argv = argv.display(),
            log = log.display()
        ),
    );
    let mut cfg = config(&dir);
    cfg.cli_path = Some(stub);
    cfg.permission_prompts = true;
    let mut session = start_stub(&cfg, "go");

    let ev = next_matching(&mut session, |e| {
        matches!(e, AgentEvent::PermissionRequest { .. })
    });
    assert_eq!(
        ev,
        AgentEvent::PermissionRequest {
            request_id: "cli-1".to_string(),
            tool: "Bash".to_string(),
            input: json!({"command": "touch x"}),
        }
    );
    session
        .respond_permission(
            "cli-1",
            PermissionReply::Deny {
                message: "no".to_string(),
            },
        )
        .unwrap();
    next_matching(&mut session, |e| matches!(e, AgentEvent::Other { .. }));

    let sent = wait_for_lines(&log, 3);
    assert_eq!(sent[1]["type"], "control_response");
    assert_eq!(sent[1]["response"]["request_id"], "cli-1");
    assert_eq!(sent[1]["response"]["response"]["behavior"], "deny");
    assert_eq!(sent[2]["response"]["subtype"], "error");
    assert_eq!(sent[2]["response"]["request_id"], "cli-2");
    let argv = fs::read_to_string(argv).unwrap();
    assert!(argv.contains("--permission-prompt-tool stdio"), "{argv}");
}

#[test]
fn no_prompt_tool_and_no_message_unless_asked() {
    let dir = tempdir();
    let argv = dir.join("argv.log");
    let log = dir.join("stdin.log");
    let stub = script(
        &dir,
        "claude-idle",
        &format!(
            "echo \"$@\" > '{}'\nwhile read -r line; do printf '%s\\n' \"$line\" >> '{}'; done\n",
            argv.display(),
            log.display()
        ),
    );
    let mut cfg = config(&dir);
    cfg.cli_path = Some(stub);
    let mut session = start_stub(&cfg, "");
    assert_eq!(
        session.next_event(Duration::from_millis(300)).unwrap(),
        None
    );
    session.close().unwrap();
    assert!(!log.exists(), "an empty prompt must not be sent");
    assert!(
        !fs::read_to_string(argv)
            .unwrap()
            .contains("--permission-prompt-tool")
    );
}

#[test]
fn only_tandem_may_set_tandem_env_names() {
    let dir = tempdir();
    let mut cfg = config(&dir);
    cfg.env.insert("TANDEM_ROLE".to_string(), "x".to_string());
    assert!(cfg.validate().is_err());
    cfg.env.clear();
    cfg.tandem_env
        .insert("TANDEM_ROLE".to_string(), "orchestrator".to_string());
    cfg.validate().unwrap();
    cfg.tandem_env
        .insert("PATH".to_string(), "/tmp".to_string());
    assert!(cfg.validate().is_err());
}

fn write_stub(dir: &Path) -> PathBuf {
    let path = dir.join("claude-sdk-stub");
    let script = format!(
        r#"#!/bin/sh
echo "$@" > "{argv}"
read -r _line
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"11111111-2222-4333-8444-555555555555","model":"claude-sonnet-4-6","apiKeySource":"none"}}'
printf '%s\n' '{{"type":"rate_limit_event","info":{{}}}}'
printf '{{"type":"assistant","message":{{"model":"claude-sonnet-4-6","content":[{{"type":"text","text":"echo: %s"}}]}}}}\n' "$STUB_MARK"
printf '%s\n' '{{"type":"result","subtype":"success","duration_ms":5,"duration_api_ms":4,"is_error":false,"num_turns":1,"session_id":"11111111-2222-4333-8444-555555555555","total_cost_usd":0.01,"usage":{{"input_tokens":10,"output_tokens":5}}}}'
while read -r _line; do :; done
"#,
        argv = dir.join("argv.log").display()
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Dir {
    _tmp: common::TempDir,
    path: PathBuf,
}

impl std::ops::Deref for Dir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

fn tempdir() -> Dir {
    let t = common::TempDir::new();
    let p = t.path().canonicalize().unwrap();
    Dir { _tmp: t, path: p }
}

const RESULT_LINE: &str = r#"{"type":"result","subtype":"success","duration_ms":5,"duration_api_ms":4,"is_error":false,"num_turns":1,"session_id":"11111111-2222-4333-8444-555555555555","total_cost_usd":0.01}"#;

fn stub_session(dir: &Path, body: &str) -> ClaudeSdkSession {
    let path = dir.join("claude-script");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = config(dir);
    cfg.cli_path = Some(path);
    start_stub(&cfg, "hello")
}

/// Linux can refuse to run a just-written script while another test's fork still holds it.
fn start_stub(cfg: &SessionConfig, prompt: &str) -> ClaudeSdkSession {
    for _ in 0..50 {
        let mut session = ClaudeSdkSession::new();
        match session.start(cfg, prompt) {
            Ok(()) => return session,
            Err(e) if e.to_string().contains("Text file busy") => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("stub stayed busy");
}

fn next(session: &mut ClaudeSdkSession) -> AgentEvent {
    session
        .next_event(Duration::from_secs(10))
        .unwrap()
        .expect("an event")
}

fn wait_for_lines(path: &Path, count: usize) -> Vec<serde_json::Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let raw = fs::read_to_string(path).unwrap_or_default();
        if raw.lines().count() >= count {
            return raw
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
        }
        assert!(std::time::Instant::now() < deadline, "got only: {raw}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn interrupt_is_sent_as_a_control_request_the_cli_understands() {
    let dir = tempdir();
    let log = dir.join("stdin.log");
    let mut session = stub_session(
        &dir,
        &format!(
            "while IFS= read -r l; do printf '%s\\n' \"$l\" >> '{}'; done",
            log.display()
        ),
    );
    session.interrupt().unwrap();

    let lines = wait_for_lines(&log, 2);
    assert_eq!(lines[0]["type"], "user");
    assert_eq!(lines[0]["message"]["content"], "hello");
    assert_eq!(lines[1]["type"], "control_request");
    assert_eq!(lines[1]["request"]["subtype"], "interrupt");
    assert!(
        lines[1]["request_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{}",
        lines[1]
    );
}

#[test]
fn a_cli_that_is_quiet_for_over_thirty_seconds_stays_connected() {
    let dir = tempdir();
    let mut session = stub_session(
        &dir,
        &format!("read -r _l; sleep 32; printf '%s\\n' '{RESULT_LINE}'; read -r _end"),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(45);
    loop {
        match session.next_event(Duration::from_secs(1)).unwrap() {
            Some(AgentEvent::Result { .. }) => break,
            Some(other) => panic!("unexpected {other:?}"),
            None => assert!(std::time::Instant::now() < deadline, "no result"),
        }
    }
}

#[test]
fn close_kills_a_cli_that_ignores_end_of_input_within_the_stop_grace() {
    let dir = tempdir();
    let mut session = stub_session(&dir, "exec sleep 30");
    let started = std::time::Instant::now();
    session.close().unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(2_500),
        "close took {:?}; stop only waits 3s",
        started.elapsed()
    );
}

#[test]
fn a_failing_cli_reports_its_stderr_then_closes() {
    let dir = tempdir();
    let mut session = stub_session(&dir, "read -r _l; echo 'boom: bad flag' >&2; exit 7");
    match next(&mut session) {
        AgentEvent::Error(e) => assert!(e.contains("boom: bad flag"), "{e}"),
        other => panic!("expected an error, got {other:?}"),
    }
    assert!(matches!(
        session.next_event(Duration::from_secs(5)),
        Err(tandem::factory::sdk::SdkError::Closed)
    ));
}

#[test]
fn an_oversized_line_is_skipped_and_the_stream_continues() {
    let dir = tempdir();
    let path = dir.join("claude-big");
    fs::write(
        &path,
        format!(
            "#!/bin/sh\nread -r _l\nhead -c 4096 /dev/zero | tr '\\0' a; echo\nprintf '%s\\n' '{RESULT_LINE}'\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = config(&dir);
    cfg.cli_path = Some(path);
    cfg.max_buffer_bytes = 1024;
    let mut session = start_stub(&cfg, "hello");

    assert!(matches!(next(&mut session), AgentEvent::Error(e) if e.contains("size limit")));
    assert!(matches!(next(&mut session), AgentEvent::Result { .. }));
}

#[test]
fn an_unsupported_control_request_is_refused_so_the_cli_never_waits() {
    let dir = tempdir();
    let log = dir.join("reply.log");
    let mut session = stub_session(
        &dir,
        &format!(
            "read -r _l; printf '%s\\n' '{{\"type\":\"control_request\",\"request_id\":\"q1\",\"request\":{{\"subtype\":\"hook_callback\"}}}}'; IFS= read -r reply; printf '%s\\n' \"$reply\" > '{}'",
            log.display()
        ),
    );
    assert!(matches!(next(&mut session), AgentEvent::Other { .. }));
    let reply = wait_for_lines(&log, 1);
    assert_eq!(reply[0]["type"], "control_response");
    assert_eq!(reply[0]["response"]["subtype"], "error");
    assert_eq!(reply[0]["response"]["request_id"], "q1");
}

#[test]
fn cli_lookup_skips_relative_path_entries() {
    use tandem::factory::sdk::claude_sdk::find_cli;
    let relative = "tests/fixtures/stub-clis";
    assert!(Path::new(relative).join("claude").is_file());
    assert_ne!(
        find_cli(Some(relative.as_ref()), None),
        Some(Path::new(relative).join("claude"))
    );
    let absolute = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    assert_eq!(
        find_cli(Some(absolute.as_os_str()), None),
        Some(absolute.join("claude"))
    );
}

#[test]
fn a_cli_that_dies_is_noticed_even_if_a_child_keeps_its_output_open() {
    let dir = tempdir();
    let mut session = stub_session(&dir, "read -r _l; sleep 20 & echo 'crashed' >&2; exit 3");
    let started = std::time::Instant::now();
    loop {
        match session.next_event(Duration::from_millis(200)).unwrap() {
            Some(AgentEvent::Error(e)) => {
                assert!(e.contains("crashed"), "{e}");
                break;
            }
            Some(other) => panic!("unexpected {other:?}"),
            None => assert!(
                started.elapsed() < Duration::from_secs(8),
                "the exit went unnoticed"
            ),
        }
    }
    assert!(matches!(
        session.next_event(Duration::from_millis(200)),
        Err(tandem::factory::sdk::SdkError::Closed)
    ));
}

#[test]
fn cli_lookup_skips_a_file_that_cannot_be_run() {
    use tandem::factory::sdk::claude_sdk::find_cli;
    let dir = tempdir();
    let plain = dir.join("plain");
    let runnable = dir.join("runnable");
    for (folder, mode) in [(&plain, 0o644), (&runnable, 0o755)] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("claude"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(folder.join("claude"), fs::Permissions::from_mode(mode)).unwrap();
    }
    let path = std::env::join_paths([&plain, &runnable]).unwrap();
    assert_eq!(find_cli(Some(&path), None), Some(runnable.join("claude")));
}
