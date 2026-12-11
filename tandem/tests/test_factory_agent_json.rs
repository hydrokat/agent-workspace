mod common;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use common::TempDir;
use common::factory_fixture::user_actor;
use serde_json::{Value, json};
use tandem::factory::sdk::auth::ClaudeAuthMode;
use tandem::factory::sdk::chat::orchestrator_dir;
use tandem::factory::sdk::control;
use tandem::factory::sdk::status::{AgentState, AgentStatus, PendingPermission, write_status};
use tandem::factory::store::FactoryStore;
use tandem::web_manager::{WebConfig, save_web_config, web_config_path};

const REQUEST: &str = "11111111-2222-4333-8444-555555555555";

struct World {
    _tmp: TempDir,
    ws: PathBuf,
    store: FactoryStore,
    idea: String,
}

fn secret() -> String {
    format!("sk-ant-api03-{}", "A1b2".repeat(24))
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new();
        let ws = tmp.path().canonicalize().unwrap();
        let store = FactoryStore::new(&ws);
        store.ensure().unwrap();
        save_web_config(
            &web_config_path(&ws.join("state/tandem")),
            &WebConfig {
                auth_token: "test-token".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let idea = store
            .create_idea("Bulk export", "csv", "user", &user_actor())
            .unwrap()
            .id;
        Self {
            _tmp: tmp,
            ws,
            store,
            idea,
        }
    }

    fn chat_dir(&self) -> PathBuf {
        orchestrator_dir(&self.store, &self.idea)
    }

    fn running_chat(&self) {
        let dir = self.chat_dir();
        fs::create_dir_all(&dir).unwrap();
        let mut status = AgentStatus::new(
            "claude-opus-4-6",
            ClaudeAuthMode::Subscription,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64(),
        );
        status.state = AgentState::AwaitingInput;
        status.cost_usd = Some(0.25);
        status.pending_permission = Some(PendingPermission {
            request_id: REQUEST.to_string(),
            tool: "Bash".to_string(),
            summary: format!("curl -H 'x-api-key: {}'", secret()),
        });
        write_status(&dir, &status).unwrap();
        let lines: String = (1..=5)
            .map(|seq| {
                let detail = if seq == 5 {
                    format!("the key is {}", secret())
                } else {
                    format!("line {seq}")
                };
                format!(
                    "{}\n",
                    json!({"seq": seq, "ts": 1.0, "kind": "assistant", "detail": detail})
                )
            })
            .collect();
        fs::write(dir.join("transcript.jsonl"), lines).unwrap();
    }

    fn web(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tandem"));
        cmd.args(args)
            .current_dir(&self.ws)
            .env("TANDEM_WORKSPACE", &self.ws)
            .env("TANDEM_FACTORY", "1")
            .env("TANDEM_INTERNAL_SURFACE", "web")
            .env("TANDEM_AUTH_TOKEN", "test-token")
            .env("HOME", &self.ws)
            .env("XDG_STATE_HOME", self.ws.join("state"));
        for name in ["TANDEM_ROLE", "TANDEM_SESSION_ID", "TMUX_PANE", "TMUX"] {
            cmd.env_remove(name);
        }
        cmd.envs(extra_env.iter().copied()).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.web(args, &[]);
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn message_file(&self, text: &str) -> String {
        let path = self.ws.join("message.txt");
        fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }
}

#[test]
fn status_control_transcript_json_shapes() {
    let w = World::new();
    w.running_chat();
    let target = format!("orchestrator:{}", w.idea);

    let status = w.json(&["factory", "agent", "status", "--idea", &w.idea, "--json"]);
    assert_eq!(status[0]["job_id"], target.as_str());
    assert_eq!(status[0]["sdk"]["cost_usd"], 0.25);
    assert_eq!(
        status[0]["sdk"]["pending_permission"]["request_id"],
        REQUEST
    );
    assert_eq!(
        w.json(&[
            "factory",
            "agent",
            "status",
            "--run",
            "r-zzzzzzzz",
            "--json"
        ]),
        json!([])
    );

    let page = w.json(&[
        "factory",
        "orchestrator",
        "transcript",
        "--idea",
        &w.idea,
        "--limit",
        "2",
        "--json",
    ]);
    let seqs = |page: &Value| -> Vec<u64> {
        page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(
        seqs(&page),
        [4, 5],
        "the first read shows the newest entries"
    );
    assert_eq!(page["last_seq"], 5);
    assert_eq!(page["agent"]["state"], "awaiting input");
    let next = w.json(&[
        "factory",
        "orchestrator",
        "transcript",
        "--idea",
        &w.idea,
        "--since",
        "1",
        "--limit",
        "2",
        "--json",
    ]);
    assert_eq!(seqs(&next), [2, 3], "later reads continue from the cursor");

    let file = w.message_file("please plan it");
    for args in [
        vec!["message", "--file", file.as_str()],
        vec!["permission", "--request", REQUEST, "--decision", "allow"],
        vec!["interrupt"],
        vec!["stop"],
    ] {
        let mut command = vec!["factory", "agent", "control", target.as_str()];
        command.extend(args);
        command.extend(["--actor", "web:alice", "--json"]);
        assert_eq!(w.json(&command)["ok"], true);
    }
    let queued: Vec<&str> = control::drain(&w.chat_dir())
        .iter()
        .map(|c| c.label())
        .collect();
    assert_eq!(queued, ["message", "permission", "interrupt", "stop"]);
    let events = fs::read_to_string(w.store.root.join("events.jsonl")).unwrap();
    assert!(events.contains("web:alice"), "{events}");
}

#[test]
fn control_route_rejects_agent_actor() {
    let w = World::new();
    w.running_chat();
    let target = format!("orchestrator:{}", w.idea);
    let approve = |actor: &str| {
        vec![
            "factory".to_string(),
            "agent".to_string(),
            "control".to_string(),
            target.clone(),
            "permission".to_string(),
            "--request".to_string(),
            REQUEST.to_string(),
            "--decision".to_string(),
            "allow".to_string(),
            "--actor".to_string(),
            actor.to_string(),
            "--json".to_string(),
        ]
    };
    let cases: [(&str, &[(&str, &str)]); 3] = [
        ("web:alice", &[("TANDEM_ROLE", "orchestrator")]),
        ("web:alice", &[("TANDEM_ROLE", "implementer")]),
        ("orchestrator-1", &[]),
    ];
    for (actor, env) in cases {
        let args = approve(actor);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = w.web(&args, env);
        assert!(!out.status.success(), "{actor} {env:?} was accepted");
    }
    assert!(control::drain(&w.chat_dir()).is_empty());
}

#[test]
fn transcript_redacted_on_read() {
    let w = World::new();
    w.running_chat();
    let transcript = w.json(&[
        "factory",
        "orchestrator",
        "transcript",
        "--idea",
        &w.idea,
        "--json",
    ]);
    let status = w.json(&["factory", "agent", "status", "--idea", &w.idea, "--json"]);
    for output in [transcript.to_string(), status.to_string()] {
        assert!(!output.contains(&secret()), "{output}");
    }
    assert_eq!(transcript["entries"].as_array().unwrap().len(), 5);
}

#[test]
fn key_status_says_where_the_key_is_without_ever_printing_it() {
    let w = World::new();
    let key = secret();
    let out = w.web(
        &["factory", "settings", "key-status", "--json"],
        &[("ANTHROPIC_API_KEY", key.as_str())],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!text.contains(&key), "{text}");
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["found"], true);
    assert_eq!(status["source"], "env ANTHROPIC_API_KEY");
    assert_eq!(status["env_name"], "ANTHROPIC_API_KEY");
}

#[test]
fn control_refuses_a_wrong_token_unsafe_files_and_bad_targets() {
    let w = World::new();
    w.running_chat();
    let target = format!("orchestrator:{}", w.idea);
    let good = w.message_file("hello");
    let link = w.ws.join("link.txt");
    std::os::unix::fs::symlink(&good, &link).unwrap();
    let huge = w.ws.join("huge.txt");
    fs::write(&huge, "x".repeat(64 * 1024 + 1)).unwrap();
    let blank = w.ws.join("blank.txt");
    fs::write(&blank, "  \n").unwrap();

    let send = |target: &str, file: &str, env: &[(&str, &str)]| {
        w.web(
            &[
                "factory",
                "agent",
                "control",
                target,
                "message",
                "--file",
                file,
                "--actor",
                "web:alice",
                "--json",
            ],
            env,
        )
    };
    let refused = [
        send(&target, &good, &[("TANDEM_AUTH_TOKEN", "guess")]),
        send(&target, link.to_str().unwrap(), &[]),
        send(&target, huge.to_str().unwrap(), &[]),
        send(&target, blank.to_str().unwrap(), &[]),
        send("orchestrator:../../etc", &good, &[]),
        send("../escape.develop.1", &good, &[]),
    ];
    for (case, out) in refused.iter().enumerate() {
        assert!(!out.status.success(), "case {case} was accepted");
    }
    assert!(control::drain(&w.chat_dir()).is_empty());
    assert!(send(&target, &good, &[]).status.success());
}
