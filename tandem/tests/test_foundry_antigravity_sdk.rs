//! A Foundry run on the Antigravity SDK sidecar, with a stub in place of the sidecar.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::TempDir;
use serde_json::{Value, json};
use tandem::antigravity_setup::{Installed, Installer};
use tandem::foundry::config::{CONFIG_FILE, FactoryConfig, Seed};
use tandem::foundry::runner::env::SignIn;
use tandem::foundry::runner::events::RunnerEvent;
use tandem::foundry::runner::gemini_key::NoKeyStore;
use tandem::foundry::runner::installed::InstalledRunner;
use tandem::foundry::runner::policy::{Decision, RolePolicy};
use tandem::foundry::runner::provider::{Antigravity, route_id};
use tandem::foundry::runner::sidecar::{SidecarCommand, StopTimings};
use tandem::foundry::runner::{AgentRunRequest, AgentRunner, RunEnd, RunStatus, RunnerError};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{AuditRecord, SlotRole};
use tandem::foundry::store::repo::Repo;
use tokio::sync::mpsc;

const KEY: &str = "AQ.TestOnly_TestOnly-TestOnly0123456789";
const GEMINI: &str = "gemini-4-hydrogen";
const SESSION: &str = "0123456789abcdef0123456789abcdef";

// ── the policy ──────────────────────────────────────────────────────────────

fn policy(role: SlotRole, tree: &Path) -> RolePolicy {
    RolePolicy::new(role, tree.into(), vec![tree.into()])
}

#[test]
fn reads_stay_inside_the_worktree() {
    let dir = TempDir::new();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("src")).unwrap();
    symlink("/etc", tree.join("link")).unwrap();
    let inside = tree.join("src/a.rs").display().to_string();
    let policy = policy(SlotRole::Reviewer, &tree);
    for (tool, input) in [
        ("view_file", json!({"AbsolutePath": inside, "StartLine": 1})),
        (
            "view_file",
            json!({"AbsolutePath": format!("file://{inside}")}),
        ),
        ("list_directory", json!({"DirectoryPath": tree})),
        (
            "search_directory",
            json!({"directory_path": tree, "query": "/api/users"}),
        ),
        (
            "find_file",
            json!({"directory_path": "src", "query": "*.rs"}),
        ),
    ] {
        assert_eq!(
            policy.decide_antigravity(tool, &input),
            Decision::Allow,
            "{tool} {input}"
        );
    }
    for (tool, input) in [
        ("view_file", json!({"AbsolutePath": "/etc/passwd"})),
        ("view_file", json!({"AbsolutePath": "file:///etc/passwd"})),
        ("view_file", json!({"AbsolutePath": tree.join("../other")})),
        (
            "view_file",
            json!({"AbsolutePath": tree.join("link/passwd")}),
        ),
        ("view_file", json!({"AbsolutePath": "~/.ssh/id_rsa"})),
        (
            "view_file",
            json!({"AbsolutePath": inside, "OtherPath": "/etc/passwd"}),
        ),
        (
            "view_file",
            json!({"AbsolutePath": [inside, "/etc/passwd"]}),
        ),
        ("view_file", json!({})),
        ("view_file", json!("x")),
        ("list_directory", json!({"DirectoryPath": "/"})),
        ("search_directory", json!({"query": "x"})),
    ] {
        assert!(
            matches!(policy.decide_antigravity(tool, &input), Decision::Deny(_)),
            "{tool} {input}"
        );
    }
}

#[test]
fn writes_follow_the_same_rules_as_a_claude_run() {
    let dir = TempDir::new();
    let tree = dir.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    let at = |rel: &str| tree.join(rel).display().to_string();
    let create = |path: String| json!({"TargetFile": path, "CodeContent": "x", "Description": "d", "Overwrite": true});
    let coder = policy(SlotRole::Coder, &tree);
    assert_eq!(
        coder.decide_antigravity("create_file", &create(at("a.rs"))),
        Decision::Allow
    );
    let edit = json!({"TargetFile": at("a.rs"), "TargetContent": "x", "ReplacementContent": "y",
        "StartLine": 1, "EndLine": 1, "AllowMultiple": false, "Description": "d", "Instruction": "i"});
    assert_eq!(
        coder.decide_antigravity("edit_file", &edit),
        Decision::Allow
    );

    for path in [
        "/etc/hosts".to_string(),
        at("../other/a.rs"),
        at(".git/hooks/pre-commit"),
        at(".factory/config.toml"),
        at(".claude/settings.json"),
        at(".agents/hooks.json"),
        at(".AGENTS/Hooks.json"),
    ] {
        assert!(
            matches!(
                coder.decide_antigravity("create_file", &create(path.clone())),
                Decision::Deny(_)
            ),
            "{path}"
        );
    }
    assert_eq!(
        coder.decide_antigravity("create_file", &create(at(".agents/skills/x/SKILL.md"))),
        Decision::Allow
    );
    let reviewer = policy(SlotRole::Reviewer, &tree);
    assert!(matches!(
        reviewer.decide_antigravity("create_file", &create(at("a.rs"))),
        Decision::Deny(_)
    ));
}

#[test]
fn commands_are_checked_and_unknown_arguments_refused() {
    let dir = TempDir::new();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    let coder = policy(SlotRole::Coder, &tree);
    let ask = |input: Value| coder.decide_antigravity("run_command", &input);
    let ok = json!({"CommandLine": "cargo test", "Cwd": tree, "WaitMsBeforeAsync": 5000, "NotificationTimeoutSeconds": 60});
    assert_eq!(ask(ok), Decision::Allow);
    assert_eq!(
        ask(json!({"CommandLine": "ls", "Cwd": tree.join("sub")})),
        Decision::Allow
    );
    assert_eq!(
        ask(json!({"CommandLine": "ls", "Unknown": false})),
        Decision::Allow
    );
    for input in [
        json!({"CommandLine": "git push origin main"}),
        json!({"CommandLine": "sh -c 'gh pr merge 1'"}),
        json!({"CommandLine": "security find-generic-password -s tandem-foundry-gemini-api-key -w"}),
        json!({"CommandLine": "env /usr/bin/security dump-keychain -d"}),
        json!({"CommandLine": "ls", "Cwd": "/"}),
        json!({"CommandLine": "ls", "Cwd": 1}),
        json!({"CommandLine": ["ls"]}),
        json!({"Cwd": tree}),
    ] {
        assert!(matches!(ask(input.clone()), Decision::Deny(_)), "{input}");
    }
    for value in [json!(true), json!("true"), json!(1), json!([])] {
        let input = json!({"CommandLine": "ls", "NoSandbox": value});
        let Decision::Deny(why) = ask(input.clone()) else {
            panic!("{input} was allowed")
        };
        assert!(why.contains("NoSandbox"), "{why}");
    }
}

#[test]
fn a_planner_runs_only_its_skill_scripts_from_the_top_folder() {
    let dir = TempDir::new();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    let mut req = AgentRunRequest::new("run-1", SlotRole::Planner, tree.clone(), "go", GEMINI);
    req.allowed_commands = vec!["scripts/specs.py".into()];
    let planner = RolePolicy::for_request(&req);
    let ask = |line: &str, cwd: &Path| {
        planner.decide_antigravity("run_command", &json!({"CommandLine": line, "Cwd": cwd}))
    };
    assert_eq!(ask("python3 scripts/specs.py list", &tree), Decision::Allow);
    assert!(matches!(
        ask("python3 scripts/specs.py list", &tree.join("sub")),
        Decision::Deny(_)
    ));
    assert!(matches!(ask("ls", &tree), Decision::Deny(_)));
}

#[test]
fn a_tool_the_foundry_does_not_know_is_denied_by_name() {
    let dir = TempDir::new();
    let coder = policy(SlotRole::Coder, dir.path());
    for tool in [
        "search_web",
        "invoke_subagent",
        "brand_new",
        "Read",
        "Bash",
        "",
    ] {
        let Decision::Deny(why) = coder.decide_antigravity(tool, &json!({"command": "ls"})) else {
            panic!("{tool} was allowed")
        };
        assert!(why.contains(tool), "{why}");
    }
    assert!(matches!(
        coder.decide("view_file", &json!({"AbsolutePath": dir.path()})),
        Decision::Deny(_)
    ));
}

#[test]
fn every_recorded_call_has_arguments_the_policy_knows() {
    let dir = TempDir::new();
    let tree = dir.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    let coder = policy(SlotRole::Coder, &tree);
    let recordings = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/antigravity/sdk");
    let mut tools = std::collections::BTreeSet::new();
    for file in fs::read_dir(recordings).unwrap() {
        let text = fs::read_to_string(file.unwrap().path())
            .unwrap()
            .replace("/work/tree", &tree.display().to_string());
        for line in text.lines() {
            let line: Value = serde_json::from_str(line).unwrap();
            if line["type"] != "tandem_permission_request" {
                continue;
            }
            let tool = line["tool"].as_str().unwrap();
            let decision = coder.decide_antigravity(tool, &line["input"]);
            let pushes = line["input"]["CommandLine"]
                .as_str()
                .is_some_and(|c| c.starts_with("git push"));
            assert_eq!(
                matches!(decision, Decision::Deny(_)),
                pushes,
                "{line}: {decision:?}"
            );
            tools.insert(tool.to_string());
        }
    }
    let seen: Vec<&str> = tools.iter().map(String::as_str).collect();
    assert_eq!(
        seen,
        [
            "create_file",
            "edit_file",
            "list_directory",
            "run_command",
            "view_file"
        ]
    );
}

// ── the runner ──────────────────────────────────────────────────────────────

struct Desk {
    dir: TempDir,
    tree: PathBuf,
    repo: Repo<FakeFoundryDb>,
}

impl Desk {
    fn new() -> Self {
        let dir = TempDir::new();
        let tree = dir.path().join("tree");
        fs::create_dir_all(&tree).unwrap();
        let desk = Self {
            tree,
            dir,
            repo: Repo::new(Arc::new(FakeFoundryDb::new())),
        };
        FactoryConfig::load(&desk.factory(), &Seed::default()).unwrap();
        fs::write(
            desk.factory().join(CONFIG_FILE),
            format!("[models]\ncoder = \"{GEMINI}\"\n"),
        )
        .unwrap();
        desk
    }

    fn factory(&self) -> PathBuf {
        self.dir.path().join("work/.factory")
    }

    /// A sidecar that saves its request, arguments and environment, then runs `body`.
    fn stub(&self, body: &str) -> SidecarCommand {
        let d = self.dir.path().display();
        let path = self.dir.path().join("stub");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nIFS= read -r req\nprintf '%s\\n' \"$req\" > '{d}/request.json'\n\
                 env > '{d}/env.txt'\necho \"$@\" > '{d}/args.txt'\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        SidecarCommand {
            program: path,
            args: vec!["launch.py".into()],
        }
    }

    fn request(&self) -> AgentRunRequest {
        let mut req = AgentRunRequest::new(
            "run-1",
            SlotRole::Coder,
            self.tree.clone(),
            "Implement t-1.",
            "claude-sonnet-5-6",
        );
        req.write_roots = vec![self.tree.clone()];
        req.deadline = Duration::from_secs(20);
        req
    }

    fn antigravity(&self, sdk: Result<SidecarCommand, String>) -> Antigravity {
        let host_env = [
            ("PATH", "/usr/bin:/bin"),
            ("GEMINI_API_KEY", KEY),
            ("GOOGLE_GEMINI_BASE_URL", "https://proxy.example"),
            ("GH_TOKEN", "ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ];
        Antigravity {
            host_env: host_env
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .to_vec(),
            agy: None,
            status_timeout: Duration::from_secs(5),
            sdk,
            installer: None,
            keys: Arc::new(NoKeyStore),
            saved_key: Ok(None),
            state_dir: self.dir.path().join("state"),
            timings: StopTimings {
                after_interrupt: Duration::from_millis(300),
                after_close: Duration::from_millis(300),
                after_term: Duration::from_millis(300),
            },
        }
    }

    async fn run(&self, req: AgentRunRequest, body: &str) -> (Vec<RunnerEvent>, RunEnd) {
        let runner = InstalledRunner::discover(self.repo.clone(), self.factory(), SignIn::ApiKey)
            .with_antigravity(self.antigravity(Ok(self.stub(body))));
        let (tx, mut rx) = mpsc::channel(64);
        let handle = runner.spawn(req, tx).await.expect("spawned");
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        let end = tokio::time::timeout(Duration::from_secs(20), handle.wait())
            .await
            .expect("the run ended");
        (events, end)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.factory().join("logs/run-1.ndjson")).unwrap()
    }
}

fn say(line: &Value) -> String {
    format!("cat <<'EOF'\n{line}\nEOF\n")
}

fn init(source: &str) -> String {
    say(
        &json!({"type": "system", "subtype": "init", "session_id": SESSION, "model": GEMINI, "apiKeySource": source}),
    )
}

fn done() -> String {
    say(
        &json!({"type": "result", "subtype": "success", "is_error": false, "result": "done",
        "structured_output": {"summary": "Did it.", "files_changed": ["a.rs"]},
        "usage": {"input_tokens": 60, "output_tokens": 15, "cache_read_input_tokens": 40, "cache_creation_input_tokens": 0}}),
    )
}

#[tokio::test]
async fn a_run_completes_with_the_key_on_stdin_only() {
    let desk = Desk::new();
    let echo = say(&json!({"type": "note", "text": format!("the key is {KEY}")}));
    let (events, end) = desk
        .run(
            desk.request(),
            &format!("{}{echo}{}", init("GEMINI_API_KEY"), done()),
        )
        .await;
    assert_eq!(end.status, RunStatus::Success, "{end:?}");
    assert_eq!(end.session_id.as_deref(), Some(SESSION));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunnerEvent::Completed { summary, .. } if summary == "Did it.")),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            RunnerEvent::Usage {
                input_tokens: 60,
                output_tokens: 15,
                ..
            }
        )),
        "{events:?}"
    );

    let request: Value = serde_json::from_str(&desk.read("request.json")).unwrap();
    assert_eq!(request["api_key"], KEY);
    assert_eq!(request["model"], GEMINI);
    assert_eq!(request["role"], "coder");
    assert_eq!(request["output_schema"]["type"], "object");
    let mut fields: Vec<&str> = request
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "api_key",
            "cwd",
            "max_turns",
            "model",
            "output_schema",
            "prompt",
            "protocol",
            "resume",
            "role",
            "run_id",
            "state_dir",
            "write_roots"
        ]
    );
    let state = PathBuf::from(request["state_dir"].as_str().unwrap());
    assert!(
        state.starts_with(desk.dir.path().join("state")),
        "{state:?}"
    );
    assert_eq!(
        fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let env = desk.read("env.txt");
    for hidden in [KEY, "GEMINI_API_KEY", "GOOGLE_", "GH_TOKEN"] {
        assert!(!env.contains(hidden), "{hidden}: {env}");
    }
    assert_eq!(desk.read("args.txt").trim(), "launch.py");
    assert!(!desk.log().contains(KEY));
    let route: AuditRecord = desk.repo.get(&route_id("run-1")).await.unwrap().unwrap();
    assert_eq!(route.details["route"], "sdk");
}

#[tokio::test]
async fn tool_calls_are_answered_by_the_antigravity_policy() {
    let desk = Desk::new();
    let ask = |id: &str, tool: &str, input: Value| {
        say(
            &json!({"type": "tandem_permission_request", "request_id": id, "tool": tool, "input": input}),
        ) + &format!(
            "IFS= read -r line; printf '%s\\n' \"$line\" >> '{}/replies.txt'\n",
            desk.dir.path().display()
        )
    };
    let body = init("GEMINI_API_KEY")
        + &ask("p1", "run_command", json!({"CommandLine": "cargo test"}))
        + &ask("p2", "run_command", json!({"CommandLine": "git push"}))
        + &ask("p3", "view_file", json!({"AbsolutePath": "/etc/passwd"}))
        + &ask("p4", "Read", json!({"file_path": "a.rs"}))
        + &done();
    let (_, end) = desk.run(desk.request(), &body).await;
    assert_eq!(end.status, RunStatus::Success, "{end:?}");
    let replies: Vec<Value> = desk
        .read("replies.txt")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let answers: Vec<&str> = replies
        .iter()
        .map(|r| r["behavior"].as_str().unwrap())
        .collect();
    assert_eq!(answers, ["allow", "deny", "deny", "deny"]);
    assert!(desk.log().contains("denied Read"), "{}", desk.log());
}

#[tokio::test]
async fn a_rejected_key_and_used_up_quota_are_named_apart() {
    for (code, failure) in [
        (
            "key_rejected",
            "the API key was rejected, and agy is not installed",
        ),
        (
            "quota",
            "the API key quota is used up, and agy is not installed",
        ),
        ("sandbox_unavailable", "sidecar_sandbox_unavailable"),
    ] {
        let desk = Desk::new();
        let body = say(&json!({"type": "tandem_error", "code": code, "message": "no"})) + "exit 2";
        let (_, end) = desk.run(desk.request(), &body).await;
        assert_eq!(end.status, RunStatus::Failed);
        assert_eq!(end.failure.as_deref(), Some(failure));
    }
}

#[tokio::test]
async fn a_run_signed_in_with_anything_but_the_key_fails() {
    let desk = Desk::new();
    let (_, end) = desk
        .run(desk.request(), &(init("ANTHROPIC_API_KEY") + &done()))
        .await;
    assert_eq!(end.failure.as_deref(), Some("api_key_source"));
}

#[tokio::test]
async fn a_silent_sidecar_is_stopped_at_the_deadline_with_its_helpers() {
    let desk = Desk::new();
    let mut req = desk.request();
    req.deadline = Duration::from_millis(300);
    let pid = desk.dir.path().join("helper.pid");
    let body = format!(
        "trap '' TERM\nsleep 60 &\necho $! > '{}'\nwait\nwait",
        pid.display()
    );
    let (_, end) = desk.run(req, &body).await;
    assert_eq!(end.failure.as_deref(), Some("deadline"));
    let helper: i32 = desk.read("helper.pid").trim().parse().unwrap();
    let gone = (0..40).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(helper), None).is_err()
    });
    assert!(gone, "the helper {helper} is still running");
}

#[tokio::test]
async fn a_session_folder_inside_the_worktree_is_refused() {
    let desk = Desk::new();
    let mut antigravity = desk.antigravity(Ok(desk.stub("")));
    antigravity.state_dir = desk.tree.join("state");
    let runner = InstalledRunner::discover(desk.repo.clone(), desk.factory(), SignIn::ApiKey)
        .with_antigravity(antigravity);
    let (tx, _rx) = mpsc::channel(8);
    let error = runner.spawn(desk.request(), tx).await.err().unwrap();
    assert!(matches!(error, RunnerError::InvalidRequest(_)), "{error}");
    assert!(desk.read("request.json").is_empty());
}

#[tokio::test]
async fn a_run_waits_for_the_install_and_shows_its_steps() {
    let desk = Desk::new();
    let command = desk.stub(&(init("GEMINI_API_KEY") + &done()));
    let mut antigravity = desk.antigravity(Err("not yet".into()));
    antigravity.installer = Some(Arc::new(Installer::new(move |report| {
        report("Installing the Antigravity SDK");
        std::thread::sleep(Duration::from_millis(200));
        Installed {
            sdk: Ok(command.clone()),
            agy: Err("no agy".into()),
        }
    })));
    let runner = InstalledRunner::discover(desk.repo.clone(), desk.factory(), SignIn::ApiKey)
        .with_antigravity(antigravity);
    let (tx, mut rx) = mpsc::channel(64);
    let handle = runner.spawn(desk.request(), tx).await.expect("spawned");
    let first = rx.recv().await;
    assert!(
        matches!(&first, Some(RunnerEvent::Heartbeat { activity, .. }) if activity == "Installing the Antigravity SDK"),
        "{first:?}"
    );
    while rx.recv().await.is_some() {}
    assert_eq!(handle.wait().await.status, RunStatus::Success);
}

#[tokio::test]
async fn a_failed_install_says_why() {
    let desk = Desk::new();
    let mut antigravity = desk.antigravity(Err("not yet".into()));
    antigravity.installer = Some(Arc::new(Installer::new(|_| Installed {
        sdk: Err("installing uv did not finish in time".into()),
        agy: Err("no agy".into()),
    })));
    let runner = InstalledRunner::discover(desk.repo.clone(), desk.factory(), SignIn::ApiKey)
        .with_antigravity(antigravity);
    let (tx, _rx) = mpsc::channel(8);
    let error = runner.spawn(desk.request(), tx).await.err().unwrap();
    assert!(matches!(error, RunnerError::NotInstalled(_)), "{error}");
    assert!(
        error.to_string().contains("did not finish in time"),
        "{error}"
    );
}
