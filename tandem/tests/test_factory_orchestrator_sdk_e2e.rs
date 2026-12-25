//! The Claude Orchestrator lifecycle on a real tmux server with the real tandem binary and
//! a stub `claude`.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use common::TempDir;
use common::factory_fixture::{TmuxSessionGuard, user_caller};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tandem::factory::auth_risk::acknowledge;
use tandem::factory::broker::terms::AuthType;
use tandem::factory::sdk::chat::orchestrator_dir;
use tandem::factory::sdk::control::{ControlCommand, enqueue};
use tandem::factory::sdk::status::{AgentState, read_status};
use tandem::factory::store::FactoryStore;
use tandem::status::factory_agents::{AgentFilter, AgentsKeyOutcome, FactoryAgents};
use tandem::tmux::client::socket_for;

const SID: &str = "11111111-2222-4333-8444-555555555555";

struct World {
    _tmp: TempDir,
    ws: PathBuf,
    home: PathBuf,
    path: String,
    socket: String,
    _guard: TmuxSessionGuard,
}

impl World {
    fn start() -> Self {
        let tmp = TempDir::new();
        let root = tmp.path().canonicalize().unwrap();
        let (ws, home, bin) = (root.join("ws"), root.join("home"), root.join("bin"));
        for dir in [&ws, &home, &bin] {
            fs::create_dir_all(dir).unwrap();
        }
        let stub = bin.join("claude");
        fs::write(
            &stub,
            format!(
                r#"#!/bin/sh
case "$1" in
  --version) echo '2.1.0 (stub)'; exit 0 ;;
  auth) echo '{{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max"}}'; exit 0 ;;
esac
echo "$@" >> '{argv}'
while read -r _line; do
  printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SID}","apiKeySource":"none"}}'
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"session_id":"{SID}","total_cost_usd":0.01}}'
done
"#,
                argv = root.join("argv.log").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let socket = socket_for(&ws);
        let guard = TmuxSessionGuard::start(socket.clone());
        let world = Self {
            _tmp: tmp,
            ws,
            home,
            path,
            socket,
            _guard: guard,
        };
        world.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
        for (name, value) in world.env() {
            world.tmux(&["set-environment", "-g", name, &value]);
        }
        FactoryStore::new(&world.ws).ensure().unwrap();
        world
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        let at = |p: &str| self.home.join(p).to_string_lossy().into_owned();
        vec![
            ("PATH", self.path.clone()),
            ("HOME", at("")),
            ("XDG_STATE_HOME", at("state")),
            ("CLAUDE_CONFIG_DIR", at(".claude")),
            ("TANDEM_WORKSPACE", self.ws.to_string_lossy().into_owned()),
            ("TANDEM_FACTORY", "1".to_string()),
        ]
    }

    fn tandem(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tandem"));
        cmd.args(args).current_dir(&self.ws);
        for name in ["TANDEM_ROLE", "TANDEM_SESSION_ID", "ANTHROPIC_API_KEY"] {
            cmd.env_remove(name);
        }
        cmd.envs(self.env()).output().unwrap()
    }

    fn tmux(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .args(["-L", &self.socket])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `(pane id, dead, runtime, argv)` of every Orchestrator pane.
    fn orchestrators(&self) -> Vec<(String, bool, String, String)> {
        self.tmux(&[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}|#{pane_dead}|#{@tandem_role}|#{@tandem_runtime}|#{@tandem_argv}",
        ])
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(5, '|');
            let (id, dead, role) = (parts.next()?, parts.next()?, parts.next()?);
            let (runtime, argv) = (parts.next()?, parts.next()?);
            (role == "orchestrator").then(|| {
                (
                    id.to_string(),
                    dead == "1",
                    runtime.to_string(),
                    argv.to_string(),
                )
            })
        })
        .collect()
    }

    /// Confirming is user-only and needs a terminal on the CLI, so record it directly.
    fn acknowledge_risk(&self) {
        acknowledge(
            &FactoryStore::new(&self.ws),
            "claude",
            Some(AuthType::Subscription),
            tandem::factory::auth_risk::method_name(Some(AuthType::Subscription)),
            "claude",
            "user",
            &user_caller(),
        )
        .unwrap();
    }

    fn start_idea(&self) -> Output {
        self.tandem(&[
            "factory",
            "idea",
            "start",
            "--cli",
            "claude",
            "--model",
            "claude-opus-4-6",
            "--json",
        ])
    }

    fn wait_for(&self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\npanes: {:?}",
                self.orchestrators()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn state(&self, idea: &str) -> Option<AgentState> {
        read_status(&orchestrator_dir(&FactoryStore::new(&self.ws), idea)).map(|s| s.state)
    }
}

fn press(view: &mut FactoryAgents, code: KeyCode) -> AgentsKeyOutcome {
    view.handle_key(&KeyEvent::new(code, KeyModifiers::NONE))
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn risky_subscription_unconfirmed_refuses_start() {
    if !common::require_tool("tmux") {
        return;
    }
    let world = World::start();
    let out = world.start_idea();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("auth_risk_not_acknowledged") || text(&out).contains("auth risk"),
        "{}",
        text(&out)
    );
    assert!(world.orchestrators().is_empty());
    assert!(
        FactoryStore::new(&world.ws)
            .list_ideas()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn start_resume_and_relaunch_go_through_the_chat_host() {
    if !common::require_tool("tmux") {
        return;
    }
    let world = World::start();
    world.acknowledge_risk();
    let out = world.start_idea();
    assert!(out.status.success(), "{}", text(&out));
    let store = FactoryStore::new(&world.ws);
    let idea = store.list_ideas().unwrap().remove(0);

    let panes = world.orchestrators();
    assert_eq!(panes.len(), 1, "{panes:?}");
    let (pane, _, runtime, argv) = panes[0].clone();
    assert_eq!(runtime, "sdk");
    assert!(
        argv.contains("orchestrator-chat") && !argv.contains("--resume"),
        "{argv}"
    );
    world.wait_for("chat idle", || {
        world.state(&idea.id) == Some(AgentState::Idle)
    });

    let dir = orchestrator_dir(&store, &idea.id);
    enqueue(
        &dir,
        &ControlCommand::Message {
            text: "hello".to_string(),
        },
    )
    .unwrap();
    world.wait_for("session bound to the idea", || {
        store
            .get_idea(&idea.id)
            .unwrap()
            .and_then(|i| i.orchestrator)
            .and_then(|o| o.conversation)
            .as_deref()
            == Some(SID)
    });
    let transcript = world.home.join(".claude/projects/ws");
    fs::create_dir_all(&transcript).unwrap();
    fs::write(transcript.join(format!("{SID}.jsonl")), "{}\n").unwrap();

    world.wait_for("the turn's cost", || {
        FactoryAgents::load(&world.ws).visible().iter().any(|row| {
            row.agent
                .sdk
                .as_ref()
                .is_some_and(|sdk| sdk.cost_usd.is_some())
        })
    });
    let mut view = FactoryAgents::load(&world.ws);
    let rows = view.visible();
    assert_eq!(rows.len(), 1, "orchestrator listed in the Agents view");
    assert_eq!(rows[0].agent.job_id, format!("orchestrator:{}", idea.id));
    assert_eq!(rows[0].agent.runtime, "sdk");
    assert_eq!(rows[0].agent.sdk.as_ref().unwrap().cost_usd, Some(0.01));
    assert_eq!(rows[0].agent.pane_id.as_deref(), Some(pane.as_str()));

    press(&mut view, KeyCode::Char('s'));
    for c in format!("orchestrator:{}", idea.id).chars() {
        press(&mut view, KeyCode::Char(c));
    }
    press(&mut view, KeyCode::Enter);
    world.wait_for("chat stopped", || {
        world.state(&idea.id) == Some(AgentState::Stopped)
    });
    assert!(
        !world.orchestrators()[0].1,
        "the ended chat stays on screen"
    );

    view.filter = AgentFilter::All;
    view.reload();
    assert_eq!(
        press(&mut view, KeyCode::Char('r')),
        AgentsKeyOutcome::ResumeOrchestrator {
            idea_id: idea.id.clone()
        }
    );
    let out = world.tandem(&["factory", "idea", "resume", &idea.id, "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    world.wait_for("relaunched in place", || {
        let panes = world.orchestrators();
        panes.len() == 1 && panes[0].0 == pane && panes[0].3.contains(SID)
    });
    world.wait_for("chat idle again", || {
        world.state(&idea.id) == Some(AgentState::Idle)
    });

    world.tmux(&["send-keys", "-t", &pane, "C-c"]);
    world.tmux(&["send-keys", "-t", &pane, "C-c"]);
    world.wait_for("pane dead", || world.orchestrators()[0].1);
    let out = world.tandem(&["factory", "idea", "resume", &idea.id, "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    world.wait_for("dead pane restarted", || {
        let panes = world.orchestrators();
        !panes[0].1 && panes[0].3.contains(SID)
    });
    world.wait_for("chat idle once more", || {
        world.state(&idea.id) == Some(AgentState::Idle)
    });

    world.tmux(&["kill-pane", "-t", &world.orchestrators()[0].0]);
    let out = world.tandem(&["factory", "idea", "resume", &idea.id, "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let panes = world.orchestrators();
    assert!(
        panes[0].3.contains("--resume") && panes[0].3.contains(SID),
        "{panes:?}"
    );
    world.wait_for("resumed claude launched", || {
        fs::read_to_string(world.ws.parent().unwrap().join("argv.log"))
            .is_ok_and(|log| log.contains(&format!("--resume {SID}")))
    });
    let idea = store.get_idea(&idea.id).unwrap().unwrap();
    assert_eq!(
        idea.orchestrator.and_then(|o| o.conversation).as_deref(),
        Some(SID)
    );
}

#[test]
fn resume_leaves_a_live_pane_that_is_not_the_chat() {
    if !common::require_tool("tmux") {
        return;
    }
    let world = World::start();
    world.acknowledge_risk();
    let out = world.start_idea();
    assert!(out.status.success(), "{}", text(&out));
    let store = FactoryStore::new(&world.ws);
    let idea = store.list_ideas().unwrap().remove(0);
    world.wait_for("chat idle", || {
        world.state(&idea.id) == Some(AgentState::Idle)
    });
    enqueue(&orchestrator_dir(&store, &idea.id), &ControlCommand::Stop).unwrap();
    world.wait_for("chat stopped", || {
        world.state(&idea.id) == Some(AgentState::Stopped)
    });

    // As after `idea bind-current` from an ordinary session: same idea, not the chat.
    let pane = world.orchestrators()[0].0.clone();
    world.tmux(&["respawn-pane", "-k", "-t", &pane, "sleep 300"]);
    world.tmux(&["set-option", "-p", "-t", &pane, "@tandem_runtime", ""]);
    let pid = || world.tmux(&["display-message", "-p", "-t", &pane, "#{pane_pid}"]);
    let before = pid();

    let out = world.tandem(&["factory", "idea", "resume", &idea.id, "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(pid(), before, "the live session was replaced");
}
