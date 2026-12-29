//! Which pane of a real Foundry tmux session carries the agent's identity, and what the
//! user-only check makes of each pane, after launch, restart and respawn.
#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::TempDir;
use tandem::commands::{foundry_dashboard_launch, foundry_orchestrator_launch};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::AuditRecord;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::tmux::client::TmuxClient;
use tandem::tmux::layout::{FOUNDRY_ZOOM_BELOW_COLS, Launch, Layout};

const AGENT_ONLY: [&str; 4] = [
    "TANDEM_ROLE",
    "TANDEM_SESSION_ID",
    "TANDEM_CLI",
    "TANDEM_COORD_DIR",
];
const WIDE: usize = 160;

type PaneEnv = HashMap<String, String>;

struct Session {
    socket: String,
    dir: TempDir,
    layout: Layout,
    guildmaster: Launch,
    dashboard: Launch,
    guildmaster_pane: String,
    dashboard_pane: String,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .args(["-L", &self.socket, "kill-server"])
            .output();
    }
}

impl Session {
    fn open(width: usize) -> Option<Self> {
        if !common::require_tool("tmux") {
            return None;
        }
        let dir = TempDir::new();
        let socket = format!("tandem-test-{}", uuid::Uuid::new_v4().simple());
        let conf = Layout::new(&TmuxClient::new(&socket, None))
            .write_conf(&dir.path().join("tandem.conf"))
            .unwrap();
        // The server takes its environment from whoever starts it, which may be an agent.
        let mut start = Command::new("tmux");
        start
            .args(["-L", &socket, "-f"])
            .arg(&conf)
            .arg("start-server");
        start.args([";", "set-option", "-g", "exit-empty", "off"]);
        for name in AGENT_ONLY {
            start.args([";", "set-environment", "-g", "-u", name]);
        }
        assert!(start.status().unwrap().success());
        let layout = Layout::new(&TmuxClient::new(&socket, Some(conf)));

        let stub = dir.path().join("stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nenv > '{0}/env.tmp.'$$\nmv '{0}/env.tmp.'$$ '{0}/env.'$$\nexec sleep 60\n",
                dir.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let stub = stub.to_string_lossy().to_string();

        let dashboard =
            foundry_dashboard_launch(Some(std::slice::from_ref(&stub)), Some(dir.path()), false);
        let mut guildmaster = foundry_orchestrator_launch(
            "claude",
            None,
            dir.path(),
            &dir.path().join("coord"),
            None,
        )
        .unwrap();
        guildmaster.argv = vec![stub, "guildmaster".to_string()];

        let mut session = Self {
            socket,
            dir,
            layout,
            guildmaster,
            dashboard,
            guildmaster_pane: String::new(),
            dashboard_pane: String::new(),
        };
        let panes = session
            .layout
            .build_foundry(width, 45, &session.guildmaster, &session.dashboard)
            .unwrap();
        session.guildmaster_pane = panes["orchestrator"].clone();
        session.dashboard_pane = panes["dashboard"].clone();
        Some(session)
    }

    fn show(&self, pane: &str, format: &str) -> String {
        self.layout
            .client
            .run_checked(&["display-message", "-p", "-t", pane, format])
            .unwrap()
            .trim()
            .to_string()
    }

    /// The environment of the process now running in `pane`.
    fn env_of(&self, pane: &str) -> PaneEnv {
        let file = self
            .dir
            .path()
            .join(format!("env.{}", self.show(pane, "#{pane_pid}")));
        wait_until("the pane's environment", || file.exists());
        std::fs::read_to_string(file)
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn restart_dead(&self, pane: &str) {
        self.env_of(pane);
        let pid = self.show(pane, "#{pane_pid}");
        assert!(
            Command::new("kill")
                .args(["-9", &pid])
                .status()
                .unwrap()
                .success()
        );
        wait_until("the pane to die", || self.show(pane, "#{pane_dead}") == "1");
        let coord = self.dir.path().join("coord");
        self.layout
            .restart(pane, &coord.to_string_lossy(), None)
            .unwrap();
        assert_ne!(self.show(pane, "#{pane_pid}"), pid);
    }

    /// Sends `/retry I#1` from `pane`: the reply, and how many retries were recorded.
    async fn retry_from(&self, pane: &str) -> (Vec<Reply>, usize) {
        let root: PathBuf = self.dir.path().canonicalize().unwrap();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
        let executor = Executor::with_agents(
            repo.clone(),
            sync,
            root,
            Arc::new(MockAgentRunner::new().recording(repo.clone())),
        );
        let executor = executor.with_env(Arc::new(|_| None));
        executor
            .execute(Action::Idea("add a status page".into()))
            .await;

        let env = self.env_of(pane);
        let role = self.show(pane, "#{@tandem_role}");
        let own_pane = pane.to_string();
        let replies = executor
            .with_env(Arc::new(move |name| env.get(name).cloned()))
            .with_pane_role(Arc::new(move |asked| {
                (asked == own_pane).then(|| role.clone())
            }))
            .execute(Action::Retry("I#1".into()))
            .await;
        let audits: Vec<AuditRecord> = repo.list().await.unwrap();
        let retries = audits.iter().filter(|a| a.action == "idea.retry").count();
        (replies, retries)
    }

    async fn assert_identities(&self, when: &str) {
        let dashboard = self.env_of(&self.dashboard_pane);
        for name in AGENT_ONLY {
            assert_eq!(dashboard.get(name), None, "{when}: dashboard has {name}");
        }
        assert_eq!(dashboard["TANDEM_FOUNDRY"], "1", "{when}");
        assert!(dashboard.contains_key("TANDEM_WORKSPACE"), "{when}");
        let (replies, retries) = self.retry_from(&self.dashboard_pane).await;
        assert!(!refused(&replies), "{when}: {replies:?}");
        assert_eq!(retries, 1, "{when}: the dashboard's /retry is accepted");

        let guildmaster = self.env_of(&self.guildmaster_pane);
        assert_eq!(guildmaster["TANDEM_ROLE"], "orchestrator", "{when}");
        assert_eq!(guildmaster["TANDEM_SESSION_ID"], "orchestrator-1", "{when}");
        for name in AGENT_ONLY {
            assert!(
                guildmaster.contains_key(name),
                "{when}: Guildmaster lacks {name}"
            );
        }
        assert_eq!(guildmaster["TANDEM_FOUNDRY"], "1", "{when}");
        assert!(guildmaster.contains_key("TANDEM_WORKSPACE"), "{when}");
        let (replies, retries) = self.retry_from(&self.guildmaster_pane).await;
        assert!(refused(&replies), "{when}: {replies:?}");
        assert_eq!(retries, 0, "{when}: a refused /retry changes nothing");
    }
}

fn refused(replies: &[Reply]) -> bool {
    matches!(replies, [Reply::Failed(why)] if why.contains("agent's terminal"))
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn only_the_guildmaster_is_an_agent_after_launch() {
    let Some(session) = Session::open(WIDE) else {
        return;
    };
    session.assert_identities("launch").await;
}

#[tokio::test]
async fn only_the_guildmaster_is_an_agent_after_a_restart() {
    let Some(session) = Session::open(WIDE) else {
        return;
    };
    session.restart_dead(&session.dashboard_pane);
    session.restart_dead(&session.guildmaster_pane);
    session.assert_identities("restart").await;
}

#[tokio::test]
async fn only_the_guildmaster_is_an_agent_after_a_respawn() {
    let Some(session) = Session::open(WIDE) else {
        return;
    };
    for (pane, launch) in [
        (&session.dashboard_pane, &session.dashboard),
        (&session.guildmaster_pane, &session.guildmaster),
    ] {
        session.env_of(pane);
        session.layout.respawn(pane, launch).unwrap();
    }
    session.assert_identities("respawn").await;
}

#[test]
fn a_restart_drops_the_identity_only_for_tandems_own_panes() {
    let Some(session) = Session::open(WIDE) else {
        return;
    };
    let pane = &session.guildmaster_pane;
    for (kind, is_agent) in [("factory-worker", true), ("", true), ("own", false)] {
        session
            .layout
            .client
            .run_checked(&["set-option", "-p", "-t", pane, "@tandem_kind", kind])
            .unwrap();
        session.restart_dead(pane);
        let env = session.env_of(pane);
        for name in AGENT_ONLY {
            assert_eq!(env.contains_key(name), is_agent, "{kind:?}: {name}");
        }
    }
}

#[test]
fn the_guildmaster_is_on_the_left_and_focused() {
    let Some(session) = Session::open(WIDE) else {
        return;
    };
    let place = "#{pane_left} #{pane_width} #{pane_active} #{window_zoomed_flag}";
    let left_cols = tandem::tmux::layout::foundry_left_cols(WIDE);
    assert_eq!(
        session.show(&session.guildmaster_pane, place),
        format!("0 {left_cols} 1 0")
    );
    assert_eq!(
        session.show(&session.dashboard_pane, place),
        format!("{} {} 0 0", left_cols + 1, WIDE - left_cols - 1)
    );
}

#[test]
fn a_narrow_terminal_opens_zoomed_on_the_guildmaster() {
    let Some(session) = Session::open(FOUNDRY_ZOOM_BELOW_COLS - 1) else {
        return;
    };
    assert_eq!(
        session.show(
            &session.guildmaster_pane,
            "#{pane_active} #{window_zoomed_flag}"
        ),
        "1 1"
    );
}
