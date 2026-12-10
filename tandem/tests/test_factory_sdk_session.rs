mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use tandem::factory::sdk::claude_sdk::ClaudeSdkSession;
use tandem::factory::sdk::fake::FakeSession;
use tandem::factory::sdk::{
    AgentEvent, AgentSession, PermissionPolicy, SdkError, SessionConfig, normalize_json,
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
        "model": "claude-sonnet-4-6", "apiKeySource": "ANTHROPIC_API_KEY", "tools": ["Read"]
    }));
    assert_eq!(
        init,
        vec![AgentEvent::Init {
            session_id: "7f3c2a10-0000-4000-8000-000000000001".to_string(),
            model: Some("claude-sonnet-4-6".to_string()),
            api_key_source: Some("ANTHROPIC_API_KEY".to_string()),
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
    assert!(!argv.contains("bypassPermissions"), "{argv}");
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
