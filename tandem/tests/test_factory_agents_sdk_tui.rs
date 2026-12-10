mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::factory::routing::ModelTier;
use tandem::factory::sdk::auth::{ClaudeAuthMode, SecretLookup};
use tandem::factory::sdk::control::{self, ControlCommand};
use tandem::factory::sdk::status::{AgentState, AgentStatus};
use tandem::factory::store::FactoryStore;
use tandem::factory::team::{AgentSummary, AssignmentSource, GlobalAgentSummary, SdkAgentInfo};
use tandem::status::factory_agents::{AgentFilter, FactoryAgents};
use tandem::status::factory_run::agent_state_text;
use tandem::status::settings_tab::SettingsTab;

use common::TempDir;

const NOW: f64 = 1_700_000_000.0;
const RUN: &str = "r-abcd1234";
const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

fn ch(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn sdk_info(state: AgentState, updated_at: f64) -> SdkAgentInfo {
    let mut status = AgentStatus::new("sonnet", ClaudeAuthMode::Subscription, NOW - 60.0);
    status.state = state;
    status.updated_at = updated_at;
    status.session_id = Some("7f3c0000-0000-4000-8000-000000000001".to_string());
    status.turns = 12;
    status.cost_usd = Some(0.84);
    status.input_tokens = Some(41_000);
    status.output_tokens = Some(6_000);
    status.last_tool = Some("Edit src/lib.rs".to_string());
    SdkAgentInfo::from_status(&status, NOW)
}

fn agent(stage: &str, cli: &str, sdk: Option<SdkAgentInfo>) -> GlobalAgentSummary {
    GlobalAgentSummary {
        idea_id: "i-abcd1234".to_string(),
        idea_title: "Export".to_string(),
        tier: Some(ModelTier::Standard),
        agent: AgentSummary {
            job_id: format!("{RUN}.{stage}.1"),
            run_id: RUN.to_string(),
            stage: stage.to_string(),
            attempt: 1,
            cli: cli.to_string(),
            model: "sonnet".to_string(),
            role: "senior-backend-dev".to_string(),
            source: AssignmentSource::Default,
            selection: None,
            job_state: "running".to_string(),
            pane_id: Some("%21".to_string()),
            pane_alive: true,
            activity: None,
            has_result: false,
            result_status: None,
            runtime: if sdk.is_some() { "sdk" } else { "interactive" }.to_string(),
            sdk,
        },
    }
}

fn render(v: &mut FactoryAgents, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    v.render(NOW, area, &mut buf);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn sdk_job(ws: &Path) -> PathBuf {
    let job = ws.join(format!(
        ".agent-workspace/factory/runs/{RUN}/jobs/{RUN}.develop.1"
    ));
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("runtime"), "sdk\n").unwrap();
    job
}

#[test]
fn sdk_rows_show_state_cost_and_detail_strip() {
    let mut v = FactoryAgents::with_agents(
        PathBuf::from("/tmp/tandem-sdk-tui"),
        vec![agent(
            "develop",
            "claude",
            Some(sdk_info(AgentState::Running, NOW - 1.0)),
        )],
    );
    let wide = render(&mut v, 130, 12);
    assert!(wide.contains("COST"), "{wide}");
    assert!(wide.contains("$0.84"), "{wide}");
    assert!(wide.contains("running"), "{wide}");
    assert!(wide.contains("i interrupt"), "{wide}");
    assert!(wide.contains("auth Subscription"), "{wide}");
    assert!(wide.contains("session 7f3c0000"), "{wide}");
    assert!(wide.contains("41k in / 6k out"), "{wide}");
    assert!(wide.contains("last Edit src/lib.rs"), "{wide}");

    let narrow = render(&mut v, 90, 12);
    assert!(!narrow.contains("COST"), "{narrow}");
}

#[test]
fn stale_and_finished_states_are_labelled() {
    let stale = sdk_info(AgentState::Running, NOW - 120.0);
    assert!(stale.stale);
    assert_eq!(stale.state, "stale");
    assert!(!stale.is_active());

    let done = sdk_info(AgentState::Completed, NOW - 120.0);
    assert_eq!(done.state, "completed");
    let row = agent("develop", "claude", Some(done));
    assert_eq!(agent_state_text(&row.agent), "completed");

    let interactive = agent("create-tests", "opencode", None);
    assert_eq!(agent_state_text(&interactive.agent), "running");
}

#[test]
fn interrupt_needs_y_and_queues_a_control_command() {
    let tmp = TempDir::new();
    let ws = tmp.path().to_path_buf();
    FactoryStore::new(&ws).ensure().unwrap();
    let job = sdk_job(&ws);
    let mut v = FactoryAgents::with_agents(
        ws.clone(),
        vec![agent(
            "develop",
            "claude",
            Some(sdk_info(AgentState::Running, NOW - 1.0)),
        )],
    );
    v.filter = AgentFilter::All;

    v.handle_key(&ch('i'));
    assert!(v.captures_input());
    assert!(render(&mut v, 130, 12).contains("Interrupt r-abcd1234.develop.1?"));
    v.handle_key(&ch('n'));
    assert!(!v.captures_input());
    assert!(v.notice.contains("cancelled"), "{}", v.notice);
    assert!(control::drain(&job).is_empty());

    v.agents = vec![agent(
        "develop",
        "claude",
        Some(sdk_info(AgentState::Running, NOW - 1.0)),
    )];
    v.handle_key(&ch('i'));
    v.handle_key(&ch('y'));
    assert_eq!(control::drain(&job), vec![ControlCommand::Interrupt]);
}

#[test]
fn interrupt_is_refused_for_interactive_and_finished_agents() {
    let mut v = FactoryAgents::with_agents(
        PathBuf::from("/tmp/tandem-sdk-tui"),
        vec![agent("create-tests", "opencode", None)],
    );
    v.handle_key(&ch('i'));
    assert!(!v.captures_input());
    assert!(v.notice.contains("interactive pane"), "{}", v.notice);

    let mut v = FactoryAgents::with_agents(
        PathBuf::from("/tmp/tandem-sdk-tui"),
        vec![agent(
            "develop",
            "claude",
            Some(sdk_info(AgentState::Completed, NOW)),
        )],
    );
    v.handle_key(&ch('i'));
    assert!(!v.captures_input());
    assert!(v.notice.contains("nothing to interrupt"), "{}", v.notice);
}

#[test]
fn interrupt_header_tag_is_clickable() {
    let mut v = FactoryAgents::with_agents(
        PathBuf::from("/tmp/tandem-sdk-tui"),
        vec![agent(
            "develop",
            "claude",
            Some(sdk_info(AgentState::Running, NOW - 1.0)),
        )],
    );
    let screen = render(&mut v, 160, 12);
    let header = screen.lines().next().unwrap();
    let col = header.find("i interrupt").unwrap() as u16;
    let key = v
        .mouse_key(&MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col + 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        })
        .unwrap();
    assert_eq!(key.code, KeyCode::Char('i'));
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

fn settings_screen(tab: &SettingsTab) -> (String, Rect, Buffer) {
    let area = Rect::new(0, 0, 120, 70);
    let mut buf = Buffer::empty(area);
    tab.render(area, &mut buf);
    let screen = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (screen, area, buf)
}

#[test]
fn settings_toggle_claude_auth_mode_and_show_key_presence_never_the_key() {
    let ws = TempDir::new();
    let mut tab = SettingsTab::default();
    tab.configure_factory(true, Some(ws.path().to_path_buf()));
    let (screen, area, _) = settings_screen(&tab);
    assert!(screen.contains("Claude auth mode"), "{screen}");
    assert!(screen.contains("(•) Subscription  ( ) API key"), "{screen}");
    assert!(
        !screen.contains("key env var"),
        "key rows only in API key mode"
    );

    let y = screen
        .lines()
        .position(|l| l.contains("Claude auth mode"))
        .unwrap() as u16;
    tab.handle_mouse(
        &MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: y,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    assert_eq!(
        tab.factory_settings.claude_auth_mode,
        ClaudeAuthMode::ApiKey
    );
    let saved = tandem::factory::settings::load(&FactoryStore::new(ws.path())).unwrap();
    assert_eq!(saved.claude_auth_mode, ClaudeAuthMode::ApiKey);

    tab.refresh_claude_auth_with(&Keys::default());
    let (screen, _, _) = settings_screen(&tab);
    assert!(screen.contains("( ) Subscription  (•) API key"), "{screen}");
    assert!(
        screen.contains("ANTHROPIC_API_KEY  ✕ not found"),
        "{screen}"
    );
    assert!(
        screen.contains("⚠ Claude workers will fail to start"),
        "{screen}"
    );

    let mut keys = Keys::default();
    keys.0
        .insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    tab.refresh_claude_auth_with(&keys);
    let (screen, _, _) = settings_screen(&tab);
    assert!(screen.contains("ANTHROPIC_API_KEY  ✓ found"), "{screen}");
    assert!(
        screen.contains("tandem-anthropic-api-key  not used"),
        "{screen}"
    );
    assert!(!screen.contains("sk-ant"), "the key is never rendered");
    assert!(format!("{:?}", tab.claude_auth).find("sk-ant").is_none());
}

#[test]
fn hostile_status_text_is_sanitized_before_render() {
    let mut status = AgentStatus::new("sonnet", ClaudeAuthMode::Subscription, NOW - 60.0);
    status.state = AgentState::Failed;
    status.updated_at = NOW;
    status.last_tool = Some("Bash \u{1b}]0;pwned\u{7}\u{1b}[2Jrm".to_string());
    status.error = Some("boom \u{1b}[31mred".to_string());
    let info = SdkAgentInfo::from_status(&status, NOW);
    let mut v = FactoryAgents::with_agents(
        PathBuf::from("/tmp/tandem-sdk-tui"),
        vec![agent("develop", "claude", Some(info))],
    );
    v.filter = AgentFilter::All;
    let screen = render(&mut v, 130, 12);
    assert!(screen.contains("failed"), "{screen}");
    assert!(screen.contains("last Bash"), "{screen}");
    assert!(!screen.contains('\u{1b}'), "{screen:?}");
    assert!(!screen.contains('\u{7}'), "{screen:?}");
}
