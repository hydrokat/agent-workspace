//! The Foundry's agent runner: the `AgentRunner` trait, the sidecar runner on a stub
//! sidecar, the role policy, the agent environment and the mock runner.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tandem::foundry::runner::env::{SignIn, sidecar_env};
use tandem::foundry::runner::events::{Finding, FindingSeverity, RunnerEvent};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::policy::{Decision, RolePolicy};
use tandem::foundry::runner::sidecar::{
    SidecarCommand, SidecarConfig, SidecarRunner, Sources, StopTimings, locate,
};
use tandem::foundry::runner::{
    AgentHandle, AgentRunRequest, AgentRunner, OutputKind, RunEnd, RunStatus,
};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, FoundryDb, Table};
use tandem::foundry::tui::inspect_overlay::read_tail;
use tokio::sync::mpsc;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("runner_{tag}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ── events ──────────────────────────────────────────────────────────────────

#[test]
fn every_event_has_the_handover_ndjson_shape() {
    for line in [
        r#"{"type":"heartbeat","activity":"running cargo test","file":"src/auth.rs"}"#,
        r#"{"type":"heartbeat","activity":"thinking"}"#,
        r#"{"type":"usage","input_tokens":5120,"output_tokens":940,"cache_tokens":2048,"cost_usd":0.042}"#,
        r#"{"type":"decision_required","severity":"DESTRUCTIVE","prompt":"Drop legacy sessions table?","options":["Drop table","Keep & deprecate"]}"#,
        r#"{"type":"review_result","approved":false,"findings":[{"file":"src/api.rs","line":84,"severity":"high","blocking":true,"comment":"Missing rate limit guard"}]}"#,
        r#"{"type":"completed","summary":"Implemented JWT refresh rotation and unit tests.","files_changed":["src/auth.rs","tests/auth_test.rs"]}"#,
    ] {
        let event: RunnerEvent =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        let back: Value = serde_json::to_value(&event).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(line).unwrap(), "{line}");
    }
    let review = RunnerEvent::ReviewResult {
        approved: false,
        findings: vec![Finding {
            file: "src/api.rs".into(),
            line: Some(84),
            severity: FindingSeverity::High,
            blocking: true,
            comment: "Missing rate limit guard".into(),
        }],
    };
    assert_eq!(
        serde_json::from_value::<RunnerEvent>(serde_json::to_value(&review).unwrap()).unwrap(),
        review
    );
}

#[test]
fn an_event_with_an_unknown_type_or_field_is_refused() {
    assert!(serde_json::from_str::<RunnerEvent>(r#"{"type":"shell","cmd":"id"}"#).is_err());
    assert!(
        serde_json::from_str::<RunnerEvent>(
            r#"{"type":"completed","summary":"s","files_changed":[],"merge":true}"#
        )
        .is_err()
    );
}

// ── environment ─────────────────────────────────────────────────────────────

fn host_env() -> Vec<(String, String)> {
    [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/me"),
        ("USER", "me"),
        ("LANG", "en_US.UTF-8"),
        ("LC_ALL", "en_US.UTF-8"),
        ("TMPDIR", "/tmp"),
        ("ANTHROPIC_API_KEY", "sk-ant-api03-test-key-value"),
        ("GH_TOKEN", "ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ("GITHUB_TOKEN", "ghp_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        ("GH_ENTERPRISE_TOKEN", "x"),
        ("GITHUB_ENTERPRISE_TOKEN", "x"),
        ("GITLAB_TOKEN", "glpat-cccccccccccccccccccc"),
        ("GLAB_TOKEN", "x"),
        ("CI_JOB_TOKEN", "x"),
        ("SSH_AUTH_SOCK", "/tmp/ssh-agent.sock"),
        ("GH_CONFIG_DIR", "/home/me/.config/gh"),
        ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
        ("SOME_APP_SECRET", "x"),
        ("TANDEM_ROLE", "orchestrator"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn names(env: &[(String, String)]) -> Vec<&str> {
    env.iter().map(|(k, _)| k.as_str()).collect()
}

fn value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

#[test]
fn the_agent_environment_is_an_allowlist_without_forge_credentials() {
    let empty = Path::new("/repo/.factory/runner/empty-config");
    let run = vec![(
        "TANDEM_RUN_SOCKET".to_string(),
        "/repo/.factory/foundry.sock".to_string(),
    )];
    let env = sidecar_env(&host_env(), SignIn::ApiKey, empty, &run);
    for secret in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GITLAB_TOKEN",
        "GLAB_TOKEN",
        "CI_JOB_TOKEN",
        "SSH_AUTH_SOCK",
        "AWS_SECRET_ACCESS_KEY",
        "SOME_APP_SECRET",
    ] {
        assert!(!names(&env).contains(&secret), "{secret} leaked: {env:?}");
    }
    for kept in [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "ANTHROPIC_API_KEY",
        "TANDEM_RUN_SOCKET",
    ] {
        assert!(names(&env).contains(&kept), "{kept} missing");
    }
    assert_eq!(
        value(&env, "GH_CONFIG_DIR"),
        Some("/repo/.factory/runner/empty-config")
    );
    assert_eq!(
        value(&env, "GLAB_CONFIG_DIR"),
        Some("/repo/.factory/runner/empty-config")
    );
    assert_eq!(
        value(&env, "TANDEM_ROLE"),
        Some("worker"),
        "the host's role is not passed on"
    );
    assert_eq!(value(&env, "GIT_TERMINAL_PROMPT"), Some("0"));
    assert_eq!(value(&env, "GIT_SSH_COMMAND"), Some("false"));
    assert_eq!(value(&env, "GIT_CONFIG_KEY_0"), Some("credential.helper"));
    assert_eq!(value(&env, "GIT_CONFIG_VALUE_0"), Some(""));
}

#[test]
fn each_sign_in_mode_passes_only_its_own_variables() {
    let mut host = host_env();
    host.push(("CLAUDE_CODE_USE_BEDROCK".into(), "1".into()));
    host.push(("AWS_REGION".into(), "eu-west-1".into()));
    host.push(("CLAUDE_CODE_USE_VERTEX".into(), "1".into()));
    host.push(("ANTHROPIC_VERTEX_PROJECT_ID".into(), "proj".into()));
    let empty = Path::new("/e");
    let api = sidecar_env(&host, SignIn::ApiKey, empty, &[]);
    assert!(names(&api).contains(&"ANTHROPIC_API_KEY"));
    assert!(!names(&api).contains(&"CLAUDE_CODE_USE_BEDROCK"));
    let bedrock = sidecar_env(&host, SignIn::Bedrock, empty, &[]);
    assert!(names(&bedrock).contains(&"CLAUDE_CODE_USE_BEDROCK"));
    assert!(names(&bedrock).contains(&"AWS_SECRET_ACCESS_KEY"));
    assert!(!names(&bedrock).contains(&"ANTHROPIC_API_KEY"));
    let vertex = sidecar_env(&host, SignIn::Vertex, empty, &[]);
    assert!(names(&vertex).contains(&"ANTHROPIC_VERTEX_PROJECT_ID"));
    assert!(!names(&vertex).contains(&"ANTHROPIC_API_KEY"));
    let login = sidecar_env(&host, SignIn::Subscription, empty, &[]);
    assert!(!names(&login).contains(&"ANTHROPIC_API_KEY"));
}

#[test]
fn run_variables_outside_the_tandem_run_prefix_are_dropped() {
    let run = vec![
        ("TANDEM_RUN_TOKEN".to_string(), "t".to_string()),
        ("GH_TOKEN".to_string(), "ghp_x".to_string()),
    ];
    let env = sidecar_env(&host_env(), SignIn::ApiKey, Path::new("/e"), &run);
    assert!(names(&env).contains(&"TANDEM_RUN_TOKEN"));
    assert!(!names(&env).contains(&"GH_TOKEN"));
}

// ── role policy ─────────────────────────────────────────────────────────────

fn policy(role: SlotRole, tree: &Path, roots: &[&Path]) -> RolePolicy {
    RolePolicy::new(
        role,
        tree.to_path_buf(),
        roots.iter().map(|r| r.to_path_buf()).collect(),
    )
}

fn denied(decision: Decision) -> bool {
    matches!(decision, Decision::Deny(_))
}

#[test]
fn forge_and_destructive_commands_are_denied_for_every_role() {
    let dir = TempDir::new("policy");
    for role in [
        SlotRole::Coder,
        SlotRole::Reviewer,
        SlotRole::Integrator,
        SlotRole::Hotfixer,
    ] {
        let p = policy(role, &dir.0, &[&dir.0]);
        for command in [
            "git push origin HEAD",
            "git push",
            "git -C . push --force",
            "git remote add evil https://x",
            "git config credential.helper store",
            "gh pr merge 1",
            "/usr/bin/gh auth token",
            "glab mr merge 2",
            "cargo test && gh pr create",
            "echo ok; git push",
            "FOO=1 gh api /user",
            "sudo gh auth status",
            "bash -c 'gh pr merge 1'",
            "sh -c \"git push\"",
            "eval gh pr list",
            "echo $(gh auth token)",
            "rm -rf .",
            "rm -rf /",
            "rm -fr ~",
            "rm -r -f ..",
        ] {
            assert!(
                denied(p.decide("Bash", &json!({ "command": command }))),
                "{role:?} allowed {command}"
            );
        }
        for command in [
            "cargo test",
            "git status",
            "git diff HEAD~1",
            "rm -rf target/debug",
            "ls -la",
        ] {
            assert_eq!(
                p.decide("Bash", &json!({ "command": command })),
                Decision::Allow,
                "{role:?} {command}"
            );
        }
    }
}

#[test]
fn writes_go_only_inside_the_write_roots_and_never_to_agent_or_git_config() {
    let dir = TempDir::new("policy_writes");
    let tree = dir.0.join("tree");
    std::fs::create_dir_all(tree.join("src")).unwrap();
    let p = policy(SlotRole::Coder, &tree, &[&tree]);
    assert_eq!(
        p.decide("Write", &json!({ "file_path": tree.join("src/a.rs") })),
        Decision::Allow
    );
    assert_eq!(
        p.decide("Edit", &json!({ "file_path": "src/lib.rs" })),
        Decision::Allow
    );
    for (tool, path) in [
        ("Write", tree.join(".claude/settings.json")),
        ("Edit", tree.join(".claude/hooks/pre.sh")),
        ("Write", tree.join(".mcp.json")),
        ("Write", tree.join(".git/hooks/pre-commit")),
        // macOS and Windows file systems ignore case.
        ("Write", tree.join(".GIT")),
        ("Write", tree.join(".Claude/settings.json")),
        ("Write", tree.join(".Factory/config.toml")),
        ("Write", tree.join(".MCP.json")),
        ("MultiEdit", tree.join("../outside.rs")),
        ("Write", PathBuf::from("/etc/passwd")),
        ("NotebookEdit", dir.0.join("elsewhere/n.ipynb")),
    ] {
        let field = if tool == "NotebookEdit" {
            "notebook_path"
        } else {
            "file_path"
        };
        assert!(
            denied(p.decide(tool, &json!({ field: path }))),
            "{tool} {}",
            path.display()
        );
    }
    assert!(denied(p.decide("Write", &json!({}))));
}

#[test]
fn read_only_roles_and_unknown_tools_are_held_back() {
    let dir = TempDir::new("policy_roles");
    let reviewer = policy(SlotRole::Reviewer, &dir.0, &[]);
    assert!(denied(
        reviewer.decide("Write", &json!({ "file_path": dir.0.join("a") }))
    ));
    assert_eq!(
        reviewer.decide("Read", &json!({ "file_path": "/etc/hosts" })),
        Decision::Allow
    );
    let planner = policy(SlotRole::Planner, &dir.0, &[&dir.0.join("specs")]);
    assert!(denied(planner.decide("Bash", &json!({ "command": "ls" }))));
    let coder = policy(SlotRole::Coder, &dir.0, &[&dir.0]);
    assert!(denied(
        coder.decide("WebFetch", &json!({ "url": "https://evil.example" }))
    ));
    assert!(denied(coder.decide("mcp__other__exfiltrate", &json!({}))));
    assert!(denied(coder.decide("SomethingNew", &json!({}))));
}

// ── locating the sidecar ────────────────────────────────────────────────────

#[test]
fn the_sidecar_is_found_in_order_and_a_missing_part_names_the_fix() {
    let installed = PathBuf::from("/data/tandem/agent/src/main.ts");
    let over = PathBuf::from("/dev/stub-sidecar");
    let checkout = PathBuf::from("/src/tandem/sidecar/src/main.ts");
    let bun = PathBuf::from("/usr/local/bin/bun");
    let claude = PathBuf::from("/usr/local/bin/claude");
    let all = Sources {
        installed: Some(installed.clone()),
        env_override: Some(over.clone()),
        checkout: Some(checkout.clone()),
        bun: Some(bun.clone()),
        claude: Some(claude.clone()),
    };
    let (command, found) = locate(&all).unwrap();
    assert_eq!(
        command,
        SidecarCommand {
            program: bun.clone(),
            args: vec![installed.display().to_string()]
        }
    );
    assert_eq!(found, claude);

    let (command, _) = locate(&Sources {
        installed: None,
        ..all.clone()
    })
    .unwrap();
    assert_eq!(
        command,
        SidecarCommand {
            program: over,
            args: vec![]
        }
    );

    let (command, _) = locate(&Sources {
        installed: None,
        env_override: None,
        ..all.clone()
    })
    .unwrap();
    assert_eq!(command.args, vec![checkout.display().to_string()]);

    let none = Sources {
        installed: None,
        env_override: None,
        checkout: None,
        ..all.clone()
    };
    assert!(locate(&none).unwrap_err().to_string().contains("./run.sh"));
    let no_bun = Sources {
        bun: None,
        env_override: None,
        ..all.clone()
    };
    let error = locate(&no_bun).unwrap_err().to_string();
    assert!(
        error.contains("bun") && error.contains("./run.sh"),
        "{error}"
    );
    let no_claude = Sources {
        claude: None,
        ..all
    };
    let error = locate(&no_claude).unwrap_err().to_string();
    assert!(
        error.contains("claude") && error.contains("./run.sh"),
        "{error}"
    );
}

// ── the sidecar runner on a stub ────────────────────────────────────────────

enum Step {
    Emit(Value),
    Raw(String),
    /// Reads one control line from stdin and records it.
    ReadControl,
    /// Records every later control line in the background.
    RecordControl,
    Sleep(u32),
    Exit(i32),
}

struct Rig {
    dir: TempDir,
    tree: PathBuf,
    repo: Repo<FakeFoundryDb>,
    runner: SidecarRunner<FakeFoundryDb>,
}

fn timings() -> StopTimings {
    StopTimings {
        after_interrupt: Duration::from_millis(300),
        after_close: Duration::from_millis(300),
        after_term: Duration::from_millis(300),
    }
}

fn write_stub(dir: &Path, steps: &[Step]) -> PathBuf {
    let d = dir.display();
    let mut body = format!(
        "#!/bin/sh\nexec 3<&0\nIFS= read -r req\nprintf '%s\\n' \"$req\" > '{d}/request.json'\nenv > '{d}/env.txt'\n"
    );
    for (i, step) in steps.iter().enumerate() {
        match step {
            Step::Emit(value) => {
                std::fs::write(dir.join(format!("emit-{i}.json")), format!("{value}\n")).unwrap();
                body.push_str(&format!("cat '{d}/emit-{i}.json'\n"));
            }
            Step::Raw(text) => {
                std::fs::write(dir.join(format!("emit-{i}.json")), text).unwrap();
                body.push_str(&format!("cat '{d}/emit-{i}.json'\n"));
            }
            Step::ReadControl => body.push_str(&format!(
                "IFS= read -r line\nprintf '%s\\n' \"$line\" >> '{d}/control.txt'\n"
            )),
            // A background job reads /dev/null in sh, so it reads the saved stdin.
            Step::RecordControl => body.push_str(&format!("cat <&3 >> '{d}/control.txt' &\n")),
            Step::Sleep(secs) => body.push_str(&format!("sleep {secs}\n")),
            Step::Exit(code) => body.push_str(&format!("exit {code}\n")),
        }
    }
    let path = dir.join("stub-sidecar");
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn rig(steps: &[Step]) -> Rig {
    rig_with(steps, |_| {})
}

fn rig_with(steps: &[Step], tweak: impl FnOnce(&mut SidecarConfig)) -> Rig {
    let dir = TempDir::new("sidecar");
    let tree = dir.0.join("worktrees/t-1");
    std::fs::create_dir_all(&tree).unwrap();
    let stub = write_stub(&dir.0, steps);
    let mut config = SidecarConfig {
        command: SidecarCommand {
            program: stub,
            args: vec![],
        },
        claude: PathBuf::from("/usr/local/bin/claude"),
        factory_dir: dir.0.join(".factory"),
        sign_in: SignIn::ApiKey,
        host_env: host_env(),
        timings: timings(),
        line_cap: 1024 * 1024,
        log_cap: 8 * 1024 * 1024,
    };
    tweak(&mut config);
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let runner = SidecarRunner::new(repo.clone(), config);
    Rig {
        dir,
        tree,
        repo,
        runner,
    }
}

fn request(rig: &Rig) -> AgentRunRequest {
    let mut req = AgentRunRequest::new(
        "run-1",
        SlotRole::Coder,
        rig.tree.clone(),
        "Implement t-1.",
        "claude-sonnet-5-5",
    );
    req.slot = Some(1);
    req.task = Some("p-1/t-1".into());
    req.sprint = Some("s-1".into());
    req.allowed_tools = vec!["Read".into()];
    req.write_roots = vec![rig.tree.clone()];
    req.output = OutputKind::Completion;
    req.deadline = Duration::from_secs(20);
    req
}

async fn run(rig: &Rig, req: AgentRunRequest) -> (Vec<RunnerEvent>, RunEnd, AgentHandle) {
    let (tx, mut rx) = mpsc::channel(64);
    let handle = rig.runner.spawn(req, tx).await.expect("spawned");
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    let end = tokio::time::timeout(Duration::from_secs(20), handle.wait())
        .await
        .expect("run ended");
    (events, end, handle)
}

fn init(source: &str) -> Value {
    json!({"type":"system","subtype":"init","session_id":"sess-1","model":"claude-sonnet-5-5",
           "apiKeySource":source,"claude_code_version":"2.1.400","permissionMode":"default"})
}

fn tool_use(name: &str, input: Value, input_tokens: u64) -> Value {
    json!({"type":"assistant","parent_tool_use_id":null,"session_id":"sess-1",
           "message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-1","name":name,"input":input}],
                      "usage":{"input_tokens":input_tokens,"output_tokens":20,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}})
}

fn result(structured: Value) -> Value {
    json!({"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"sess-1",
           "total_cost_usd":0.05,
           "modelUsage":{
               "claude-sonnet-5-5":{"inputTokens":5120,"outputTokens":940,"cacheReadInputTokens":2000,"cacheCreationInputTokens":48,"costUSD":0.042,"webSearchRequests":0,"contextWindow":200000,"maxOutputTokens":64000},
               "claude-haiku-5-5":{"inputTokens":100,"outputTokens":10,"cacheReadInputTokens":0,"cacheCreationInputTokens":0,"costUSD":0.008,"webSearchRequests":0,"contextWindow":200000,"maxOutputTokens":64000}},
           "structured_output":structured})
}

fn completion() -> Value {
    json!({"summary":"Implemented t-1.","files_changed":["src/a.rs","tests/a.rs"]})
}

fn exit_line(code: i32) -> Value {
    json!({"type":"tandem_exit","run_id":"run-1","code":code,"reason":"completed"})
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

#[tokio::test]
async fn the_stub_sidecar_never_sees_forge_credentials() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(result(completion())),
        Step::Emit(exit_line(0)),
    ]);
    let (_, end, _) = run(&rig, request(&rig)).await;
    assert_eq!(end.status, RunStatus::Success, "{end:?}");
    let env = read(&rig.dir.0, "env.txt");
    for secret in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "GLAB_TOKEN",
        "CI_JOB_TOKEN",
        "SSH_AUTH_SOCK",
        "ghp_",
        "glpat-",
    ] {
        assert!(
            !env.contains(secret),
            "{secret} reached the sidecar:\n{env}"
        );
    }
    assert!(
        !env.contains("/home/me/.config/gh"),
        "the real gh config dir reached the sidecar"
    );
    let gh_dir = env
        .lines()
        .find_map(|line| line.strip_prefix("GH_CONFIG_DIR="))
        .expect("GH_CONFIG_DIR is set");
    let entries = std::fs::read_dir(gh_dir)
        .expect("an empty config dir exists")
        .count();
    assert_eq!(entries, 0, "the forge config dir is empty");
    assert_eq!(
        std::fs::metadata(gh_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[tokio::test]
async fn the_run_request_carries_the_host_rules() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(result(completion())),
        Step::Emit(exit_line(0)),
    ]);
    let mut req = request(&rig);
    req.unix_sockets = vec![rig.dir.0.join(".factory/foundry.sock")];
    run(&rig, req).await;
    let sent: Value = serde_json::from_str(read(&rig.dir.0, "request.json").trim()).unwrap();
    assert_eq!(sent["protocol"], 1);
    assert_eq!(sent["run_id"], "run-1");
    assert_eq!(sent["role"], "coder");
    assert_eq!(sent["claude_path"], "/usr/local/bin/claude");
    assert_eq!(sent["cwd"], rig.tree.display().to_string());
    assert_eq!(sent["write_roots"], json!([rig.tree.display().to_string()]));
    assert_eq!(sent["permission_mode"], "default");
    assert_eq!(sent["output_schema"]["additionalProperties"], false);
    let denied = sent["disallowed_tools"].as_array().unwrap();
    for rule in [
        "Bash(git push *)",
        "Bash(git remote *)",
        "Bash(gh *)",
        "Bash(glab *)",
        "WebFetch",
    ] {
        assert!(
            denied.contains(&json!(rule)),
            "{rule} missing from {denied:?}"
        );
    }
    assert_eq!(
        sent["unix_sockets"],
        json!([rig
            .dir
            .0
            .join(".factory/foundry.sock")
            .display()
            .to_string()])
    );
}

#[tokio::test]
async fn a_completed_run_reports_usage_and_writes_the_ledger_and_the_run_record() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(tool_use("Bash", json!({"command":"cargo test"}), 100)),
        Step::Emit(result(completion())),
        Step::Emit(exit_line(0)),
    ]);
    let (events, end, _) = run(&rig, request(&rig)).await;
    assert_eq!(end.status, RunStatus::Success);
    assert_eq!(end.session_id.as_deref(), Some("sess-1"));
    assert!(
        events.contains(&RunnerEvent::Heartbeat {
            activity: "Bash: cargo test".into(),
            file: None
        }),
        "{events:?}"
    );
    let usage = events
        .iter()
        .find(|e| matches!(e, RunnerEvent::Usage { .. }))
        .expect("usage");
    assert_eq!(
        usage,
        &RunnerEvent::Usage {
            input_tokens: 5220,
            output_tokens: 950,
            cache_tokens: 2048,
            cost_usd: 0.05
        }
    );
    assert_eq!(
        events.last(),
        Some(&RunnerEvent::Completed {
            summary: "Implemented t-1.".into(),
            files_changed: vec!["src/a.rs".into(), "tests/a.rs".into()],
        })
    );

    let ledger: Vec<TokenLedgerRecord> = rig.repo.list().await.unwrap();
    assert_eq!(ledger.len(), 2, "one row per model");
    let tokens: u64 = ledger
        .iter()
        .map(|r| r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_write_tokens)
        .sum();
    assert_eq!(
        tokens,
        5220 + 950 + 2048,
        "the ledger equals the usage event"
    );
    let cost: f64 = ledger.iter().map(|r| r.cost_usd).sum();
    assert!((cost - 0.05).abs() < 1e-9);
    assert!(
        ledger
            .iter()
            .all(|r| r.run.as_deref() == Some("run-1") && r.sprint.as_deref() == Some("s-1"))
    );

    let record: WorkerRunRecord = rig.repo.get("run-1").await.unwrap().expect("a worker run");
    assert_eq!(record.status, "SUCCESS");
    assert_eq!(record.tokens_used, 5220 + 950 + 2048);
    assert!((record.cost_usd - 0.05).abs() < 1e-9);
    assert_eq!(record.task, "p-1/t-1");
}

#[tokio::test]
async fn permission_requests_are_answered_by_the_role_policy() {
    let ask = |id: &str, tool: &str, input: Value| json!({"type":"tandem_permission_request","request_id":id,"tool":tool,"input":input});
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(ask(
            "perm-1",
            "Bash",
            json!({"command":"git push origin HEAD"}),
        )),
        Step::ReadControl,
        Step::Emit(ask("perm-2", "Bash", json!({"command":"cargo test"}))),
        Step::ReadControl,
        Step::Emit(ask(
            "perm-3",
            "Write",
            json!({"file_path":".claude/settings.json","content":"{}"}),
        )),
        Step::ReadControl,
        Step::Emit(ask("perm-4", "Bash", json!({"command":"gh pr merge 1"}))),
        Step::ReadControl,
        Step::Emit(result(completion())),
        Step::Emit(exit_line(0)),
    ]);
    let (_, end, _) = run(&rig, request(&rig)).await;
    assert_eq!(end.status, RunStatus::Success);
    let replies: Vec<Value> = read(&rig.dir.0, "control.txt")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let behaviors: Vec<(&str, &str)> = replies
        .iter()
        .map(|r| {
            (
                r["request_id"].as_str().unwrap(),
                r["behavior"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        behaviors,
        [
            ("perm-1", "deny"),
            ("perm-2", "allow"),
            ("perm-3", "deny"),
            ("perm-4", "deny")
        ]
    );
    assert!(replies.iter().all(|r| r["type"] == "permission_reply"));
}

#[tokio::test]
async fn a_decision_ends_the_run_and_reaches_the_host() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(
            json!({"type":"tandem_decision","run_id":"run-1","severity":"DESTRUCTIVE",
                          "prompt":"Drop legacy sessions table?","options":["Drop table","Keep & deprecate"]}),
        ),
        Step::ReadControl,
        Step::Emit(exit_line(3)),
        Step::Exit(3),
    ]);
    let (events, end, _) = run(&rig, request(&rig)).await;
    assert!(events.contains(&RunnerEvent::DecisionRequired {
        severity: QuestionSeverity::Destructive,
        prompt: "Drop legacy sessions table?".into(),
        options: vec!["Drop table".into(), "Keep & deprecate".into()],
    }));
    assert_eq!(
        end.status,
        RunStatus::Success,
        "asking is a finished run: {end:?}"
    );
    assert!(read(&rig.dir.0, "control.txt").contains(r#""type":"close""#));
}

#[tokio::test]
async fn a_sign_in_that_differs_from_the_configured_mode_fails_the_run() {
    for source in ["oauth", "/login managed key", "none"] {
        let rig = rig(&[
            Step::Emit(init(source)),
            Step::RecordControl,
            Step::Emit(result(completion())),
            Step::Sleep(5),
        ]);
        let (events, end, _) = run(&rig, request(&rig)).await;
        assert_eq!(end.status, RunStatus::Failed, "{source}");
        assert_eq!(end.failure.as_deref(), Some("api_key_source"), "{source}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, RunnerEvent::Completed { .. })),
            "{source}"
        );
    }
    let rig = rig_with(
        &[
            Step::Emit(init("/login managed key")),
            Step::Emit(result(completion())),
            Step::Emit(exit_line(0)),
        ],
        |config| config.sign_in = SignIn::Subscription,
    );
    assert_eq!(run(&rig, request(&rig)).await.1.status, RunStatus::Success);
}

#[tokio::test]
async fn a_structured_result_that_does_not_validate_fails_the_run() {
    for output in [
        json!({"summary":"x","files_changed":["src/a.rs"],"merge_now":true}),
        json!({"summary":"x","files_changed":["../../etc/passwd"]}),
        json!({"summary":"x","files_changed":["/etc/passwd"]}),
        json!({"summary":"x"}),
        Value::Null,
    ] {
        let rig = rig(&[
            Step::Emit(init("ANTHROPIC_API_KEY")),
            Step::Emit(result(output.clone())),
            Step::Emit(exit_line(0)),
        ]);
        let (events, end, _) = run(&rig, request(&rig)).await;
        assert_eq!(end.status, RunStatus::Failed, "{output}");
        assert_eq!(end.failure.as_deref(), Some("invalid_output"), "{output}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, RunnerEvent::Completed { .. }))
        );
    }
}

#[tokio::test]
async fn a_review_run_reports_its_findings() {
    let review = json!({"approved":false,"findings":[{"file":"src/api.rs","line":84,"severity":"high","blocking":true,"comment":"Missing rate limit guard"}]});
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(result(review)),
        Step::Emit(exit_line(0)),
    ]);
    let mut req = request(&rig);
    req.role = SlotRole::Reviewer;
    req.write_roots = vec![];
    req.output = OutputKind::Review;
    let (events, end, _) = run(&rig, req).await;
    assert_eq!(end.status, RunStatus::Success);
    assert!(
        matches!(events.last(), Some(RunnerEvent::ReviewResult { approved: false, findings }) if findings.len() == 1)
    );
}

#[tokio::test]
async fn an_oversized_line_fails_the_run_cleanly() {
    let rig = rig_with(
        &[
            Step::Emit(init("ANTHROPIC_API_KEY")),
            Step::Raw(format!("{}\n", "x".repeat(10_000))),
            Step::RecordControl,
            Step::Sleep(5),
        ],
        |config| config.line_cap = 4096,
    );
    let (_, end, _) = run(&rig, request(&rig)).await;
    assert_eq!(end.status, RunStatus::Failed);
    assert_eq!(end.failure.as_deref(), Some("line_too_large"));
}

#[tokio::test]
async fn a_run_past_its_deadline_is_interrupted_closed_then_terminated() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::RecordControl,
        Step::Sleep(30),
    ]);
    let mut req = request(&rig);
    // Long enough for a loaded machine to start the stub before the deadline.
    req.deadline = Duration::from_secs(2);
    let started = std::time::Instant::now();
    let (_, end, _) = run(&rig, req).await;
    assert_eq!(end.status, RunStatus::Failed);
    assert_eq!(end.failure.as_deref(), Some("deadline"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the stub was killed"
    );
    let control = read(&rig.dir.0, "control.txt");
    let interrupt = control
        .find(r#""type":"interrupt""#)
        .expect("interrupt sent");
    let close = control.find(r#""type":"close""#).expect("close sent");
    assert!(interrupt < close, "{control}");
    let record: WorkerRunRecord = rig.repo.get("run-1").await.unwrap().unwrap();
    assert_eq!(record.status, "FAILED");
    assert_eq!(record.failure_kind.as_deref(), Some("deadline"));
}

#[tokio::test]
async fn checkpoint_and_stop_preempts_the_run() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::RecordControl,
        Step::Sleep(30),
    ]);
    let (tx, mut rx) = mpsc::channel(64);
    let handle = rig.runner.spawn(request(&rig), tx).await.unwrap();
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::timeout(
        Duration::from_secs(10),
        rig.runner.checkpoint_and_stop(&handle),
    )
    .await
    .expect("stopped in time")
    .unwrap();
    let end = handle.wait().await;
    assert_eq!(end.status, RunStatus::Preempted);
    let record: WorkerRunRecord = rig.repo.get("run-1").await.unwrap().unwrap();
    assert_eq!(record.status, "PREEMPTED");
}

#[tokio::test]
async fn a_spawn_with_no_budget_left_is_refused_and_starts_nothing() {
    let rig = rig(&[Step::Emit(result(completion()))]);
    let mut req = request(&rig);
    req.budget_tokens = Some(0);
    let (tx, _rx) = mpsc::channel(4);
    let error = rig.runner.spawn(req, tx).await.unwrap_err();
    assert!(error.to_string().contains("budget"), "{error}");
    assert!(
        !rig.dir.0.join("request.json").exists(),
        "no sidecar was started"
    );
}

#[tokio::test]
async fn a_run_that_crosses_its_budget_is_interrupted() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::RecordControl,
        Step::Emit(tool_use("Bash", json!({"command":"cargo build"}), 100)),
        Step::Emit(tool_use("Bash", json!({"command":"cargo test"}), 1000)),
        Step::Sleep(30),
    ]);
    let mut req = request(&rig);
    req.budget_tokens = Some(500);
    let (_, end, _) = run(&rig, req).await;
    assert_eq!(end.status, RunStatus::Failed);
    assert_eq!(end.failure.as_deref(), Some("budget"));
    assert!(read(&rig.dir.0, "control.txt").contains(r#""type":"interrupt""#));
}

#[tokio::test]
async fn every_line_is_logged_redacted_in_a_private_ndjson_file() {
    let rig = rig(&[
        Step::Emit(init("ANTHROPIC_API_KEY")),
        Step::Emit(
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}]}}),
        ),
        Step::Emit(json!({"type":"some_future_type","x":1})),
        Step::Emit(result(completion())),
        Step::Emit(exit_line(0)),
    ]);
    let (events, end, _) = run(&rig, request(&rig)).await;
    assert_eq!(end.status, RunStatus::Success, "an unknown type is ignored");
    assert!(
        events
            .iter()
            .all(|e| !format!("{e:?}").contains("some_future_type"))
    );
    let log = rig.dir.0.join(".factory/logs/run-1.ndjson");
    assert_eq!(
        std::fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains("sk-ant-api03-AAAA"), "{text}");
    assert!(
        text.contains("some_future_type"),
        "unknown lines are still logged"
    );
    assert!(
        text.contains(r#""runner_event""#),
        "mapped events are logged"
    );
    for line in text.lines() {
        serde_json::from_str::<Value>(line).unwrap_or_else(|e| panic!("not NDJSON: {line}: {e}"));
    }
    let record: WorkerRunRecord = rig.repo.get("run-1").await.unwrap().unwrap();
    assert_eq!(record.log_path.as_deref(), Some(log.to_str().unwrap()));
    let shown = read_tail(&rig.dir.0.join(".factory/logs"), &log).unwrap();
    assert!(
        shown.iter().any(|l| l.contains("run ended: SUCCESS")),
        "{shown:?}"
    );
    assert!(shown.iter().all(|l| !l.starts_with("{\"at\"")), "{shown:?}");
}

#[tokio::test]
async fn a_full_event_channel_drops_heartbeats_but_never_the_completion() {
    let mut steps = vec![Step::Emit(init("ANTHROPIC_API_KEY"))];
    for _ in 0..50 {
        steps.push(Step::Emit(tool_use(
            "Read",
            json!({"file_path":"src/a.rs"}),
            1,
        )));
    }
    steps.push(Step::Emit(result(completion())));
    steps.push(Step::Emit(exit_line(0)));
    let rig = rig(&steps);
    let (tx, mut rx) = mpsc::channel(2);
    let handle = rig.runner.spawn(request(&rig), tx).await.unwrap();
    // Wait for the channel to fill however slowly the sidecar starts, then give it
    // time to emit past a full channel.
    for _ in 0..500 {
        if rx.len() == rx.max_capacity() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rx.len(), rx.max_capacity(), "the channel never filled");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    assert_eq!(handle.wait().await.status, RunStatus::Success);
    let heartbeats = events
        .iter()
        .filter(|e| matches!(e, RunnerEvent::Heartbeat { .. }))
        .count();
    assert!(
        heartbeats < 50,
        "expected heartbeats to be dropped while the channel was full (got {heartbeats})"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunnerEvent::Usage { .. }))
    );
    assert!(matches!(events.last(), Some(RunnerEvent::Completed { .. })));
}

#[tokio::test]
async fn a_sidecar_that_exits_without_a_result_fails_the_run() {
    let rig = rig(&[Step::Emit(init("ANTHROPIC_API_KEY")), Step::Exit(2)]);
    let (_, end, _) = run(&rig, request(&rig)).await;
    assert_eq!(end.status, RunStatus::Failed);
    let record: WorkerRunRecord = rig.repo.get("run-1").await.unwrap().unwrap();
    assert_eq!(record.status, "FAILED");
}

// ── the mock runner ─────────────────────────────────────────────────────────

#[tokio::test]
async fn the_mock_runner_replays_ndjson_and_records_requests() {
    let script = concat!(
        r#"{"type":"heartbeat","activity":"reading"}"#,
        "\n",
        r#"{"type":"usage","input_tokens":10,"output_tokens":5,"cache_tokens":0,"cost_usd":0.001}"#,
        "\n",
        r#"{"type":"completed","summary":"done","files_changed":[]}"#,
        "\n",
    );
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let mock = MockAgentRunner::new().recording(repo.clone());
    mock.push_ndjson(script).unwrap();
    let dir = TempDir::new("mock");
    let mut req = AgentRunRequest::new("run-m", SlotRole::Coder, dir.0.clone(), "go", "m");
    req.sprint = Some("s-1".into());
    let (tx, mut rx) = mpsc::channel(8);
    let handle = mock.spawn(req, tx).await.unwrap();
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    assert_eq!(events.len(), 3);
    assert_eq!(handle.wait().await.status, RunStatus::Success);
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(mock.requests()[0].run_id, "run-m");
    let ledger: Vec<TokenLedgerRecord> = repo.list().await.unwrap();
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].input_tokens, 10);
    assert!(
        repo.db()
            .get(Table::WorkerRun, "run-m")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_mock_run_can_be_held_until_it_is_stopped() {
    let mock = MockAgentRunner::new();
    mock.push_hold(vec![RunnerEvent::Heartbeat {
        activity: "working".into(),
        file: None,
    }]);
    let dir = TempDir::new("mock_hold");
    let (tx, mut rx) = mpsc::channel(8);
    let handle = mock
        .spawn(
            AgentRunRequest::new("run-h", SlotRole::Coder, dir.0.clone(), "go", "m"),
            tx,
        )
        .await
        .unwrap();
    assert!(matches!(
        rx.recv().await,
        Some(RunnerEvent::Heartbeat { .. })
    ));
    mock.checkpoint_and_stop(&handle).await.unwrap();
    assert_eq!(handle.wait().await.status, RunStatus::Preempted);
    assert_eq!(mock.stops(), vec!["run-h".to_string()]);
}

#[test]
fn a_malformed_mock_script_is_refused() {
    let mock = MockAgentRunner::new();
    assert!(mock.push_ndjson(r#"{"type":"completed"}"#).is_err());
}

#[tokio::test]
async fn claude_code_below_the_workspace_minimum_is_refused_with_the_fix() {
    for (minimum, status) in [
        ("2.1.401", RunStatus::Failed),
        ("2.1.400", RunStatus::Success),
    ] {
        let rig = rig(&[
            Step::Emit(init("ANTHROPIC_API_KEY")),
            Step::Emit(result(completion())),
            Step::Emit(exit_line(0)),
        ]);
        let settings = rig.dir.0.join(".agent-workspace/tandem");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            settings.join("min-versions.env"),
            format!("TANDEM_MIN_NODE=20\nTANDEM_MIN_CLAUDE={minimum}\n"),
        )
        .unwrap();

        let (_, end, _) = run(&rig, request(&rig)).await;

        assert_eq!(end.status, status, "{minimum}: {end:?}");
        if status == RunStatus::Failed {
            assert_eq!(end.failure.as_deref(), Some("claude_outdated"));
            let log = read(&rig.dir.0.join(".factory/logs"), "run-1.ndjson");
            assert!(log.contains("run ./run.sh"), "{log}");
        }
    }
}
