//! `/settings`: what may be written to `.factory/config.toml`, the sign-in that
//! needs the user's word before an agent starts, and each role's model.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::config::{CONFIG_FILE, FactoryConfig, MODELS, Seed};
use tandem::foundry::orchestrator::planner::PlannerConfig;
use tandem::foundry::runner::env::SignIn;
use tandem::foundry::runner::installed::InstalledRunner;
use tandem::foundry::runner::session::RunnerConfig;
use tandem::foundry::runner::settings::apply_settings;
use tandem::foundry::runner::{AgentRunRequest, AgentRunner, RunnerError};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{AuditRecord, SlotRole};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::foundry::tui::app::FoundryApp;

struct Desk {
    dir: TempDir,
    repo: Repo<FakeFoundryDb>,
}

impl Desk {
    fn new() -> Self {
        let desk = Self {
            dir: TempDir::new(),
            repo: Repo::new(Arc::new(FakeFoundryDb::new())),
        };
        FactoryConfig::load(&desk.factory(), &Seed::default()).unwrap();
        desk
    }

    fn factory(&self) -> PathBuf {
        self.dir.path().join(".factory")
    }

    fn file(&self) -> String {
        fs::read_to_string(self.factory().join(CONFIG_FILE)).unwrap()
    }

    fn config(&self) -> FactoryConfig {
        FactoryConfig::parse(&self.file()).unwrap()
    }

    fn executor(&self, agent: bool) -> Executor<FakeFoundryDb> {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), self.dir.path()));
        Executor::new(self.repo.clone(), sync, self.dir.path().to_path_buf()).with_env(Arc::new(
            move |name| (agent && name == "TANDEM_ROLE").then(|| "worker".to_string()),
        ))
    }

    async fn set(&self, key: &str, value: &str) -> Reply {
        let action = Action::SetSetting {
            key: key.into(),
            value: value.into(),
        };
        self.executor(false).execute(action).await.remove(0)
    }

    async fn audited(&self) -> Vec<AuditRecord> {
        self.repo.list().await.unwrap()
    }

    fn request(&self, role: SlotRole) -> AgentRunRequest {
        AgentRunRequest::new("run-1", role, self.dir.path().into(), "go", "default-model")
    }
}

fn refusal(reply: Reply) -> String {
    match reply {
        Reply::Failed(why) => why,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn default_models_are_ones_the_settings_offer() {
    let planner = PlannerConfig::default().model;
    let worker = RunnerConfig::default().model;
    assert_eq!(planner, "claude-opus-5-6");
    assert_eq!(worker, "claude-sonnet-5-6");
    for model in [&planner, &worker] {
        assert!(MODELS.contains(&model.as_str()), "{model}");
    }
}

#[tokio::test]
async fn a_setting_is_written_in_place_private_and_audited() {
    let desk = Desk::new();
    let before = desk.file();
    for (key, value) in [
        ("max_workers", "3"),
        ("token_budget", "900000"),
        ("review_cycle_cap", "2"),
        ("ci_fix_cap", "4"),
        ("models.coder", "claude-opus-5-5"),
        ("models.planner", "claude-sonnet-4-6"),
        ("sign_in", "bedrock"),
        ("sign_in", "vertex"),
    ] {
        let reply = desk.set(key, value).await;
        assert!(matches!(reply, Reply::Settings { .. }), "{key}: {reply:?}");
    }
    let config = desk.config();
    assert_eq!((config.max_workers, config.token_budget), (3, 900_000));
    assert_eq!((config.review_cycle_cap, config.ci_fix_cap), (2, 4));
    assert_eq!(config.models.coder.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(config.models.planner.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(config.sign_in, SignIn::Vertex);
    for line in before.lines().filter(|l| l.starts_with("# ")) {
        assert!(desk.file().contains(line), "comment lost: {line}");
    }
    let mode = fs::metadata(desk.factory().join(CONFIG_FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(desk.audited().await.len(), 8);
}

#[tokio::test]
async fn bad_values_are_refused_and_never_written() {
    let desk = Desk::new();
    let before = desk.file();
    for (key, value, says) in [
        ("max_workers", "0", "1 to 16"),
        ("max_workers", "many", "whole number"),
        ("review_cycle_cap", "11", "1 to 10"),
        ("models.coder", "gpt-9", "model"),
        ("models.boss", "claude-opus-5-5", "unknown"),
        ("sign_in", "cookie", "sign_in"),
        ("staging", "x", "cannot be changed here"),
        ("models.coder", "sk-ant-api03-secret", "ANTHROPIC_API_KEY"),
        ("sign_in", "sk-ant-api03-secret", "ANTHROPIC_API_KEY"),
    ] {
        let why = refusal(desk.set(key, value).await);
        assert!(why.contains(says), "{key}={value}: {why}");
        assert!(!why.contains("secret"), "{why}");
    }
    assert_eq!(desk.file(), before);
}

#[tokio::test]
async fn a_hand_written_file_is_checked_too() {
    for source in [
        "sign_in = \"cookie\"",
        "[models]\ncoder = \"gpt-9\"",
        "[models]\nboss = \"claude-opus-5-5\"",
        "models = 3",
    ] {
        assert!(FactoryConfig::parse(source).is_err(), "{source}");
    }
}

#[tokio::test]
async fn an_agent_changes_nothing_and_the_attempt_is_recorded() {
    let desk = Desk::new();
    let before = desk.file();
    let action = Action::SetSetting {
        key: "max_workers".into(),
        value: "2".into(),
    };
    refusal(desk.executor(true).execute(action).await.remove(0));
    refusal(
        desk.executor(true)
            .execute(Action::ConfirmSignIn)
            .await
            .remove(0),
    );
    assert_eq!(desk.file(), before);
    let audited = desk.audited().await;
    assert_eq!(audited.len(), 2, "{audited:?}");
    assert!(
        audited.iter().all(|a| a.action == "settings.refused"),
        "{audited:?}"
    );
}

#[tokio::test]
async fn claude_login_starts_nothing_until_the_user_confirms_it() {
    let desk = Desk::new();
    desk.set("sign_in", "subscription").await;
    let runner = InstalledRunner::discover(desk.repo.clone(), desk.factory(), SignIn::ApiKey);
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let error = runner
        .spawn(desk.request(SlotRole::Coder), tx)
        .await
        .err()
        .unwrap();
    assert!(matches!(error, RunnerError::Refused(_)), "{error}");
    assert!(error.to_string().contains("/settings"), "{error}");

    desk.executor(false).execute(Action::ConfirmSignIn).await;
    let mut request = desk.request(SlotRole::Coder);
    apply_settings(&desk.repo, &desk.factory(), &mut request)
        .await
        .unwrap();
    assert_eq!(request.sign_in, Some(SignIn::Subscription));
}

#[tokio::test]
async fn each_role_runs_on_its_model_or_the_default() {
    let desk = Desk::new();
    desk.set("models.reviewer", "claude-opus-5-5").await;
    for (role, model) in [
        (SlotRole::Reviewer, "claude-opus-5-5"),
        (SlotRole::Coder, "default-model"),
    ] {
        let mut request = desk.request(role);
        apply_settings(&desk.repo, &desk.factory(), &mut request)
            .await
            .unwrap();
        assert_eq!(request.model, model, "{role:?}");
        assert_eq!(request.sign_in, Some(SignIn::ApiKey));
    }

    fs::write(desk.factory().join(CONFIG_FILE), "max_workers = 99").unwrap();
    let mut request = desk.request(SlotRole::Coder);
    let error = apply_settings(&desk.repo, &desk.factory(), &mut request)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("max_workers"), "{error}");
}

fn press(app: &mut FoundryApp, code: KeyCode) -> Vec<Action> {
    app.handle_key(&KeyEvent::new(code, KeyModifiers::NONE));
    app.take_actions()
}

fn typed(app: &mut FoundryApp, text: &str) -> Vec<Action> {
    text.chars()
        .flat_map(|c| press(app, KeyCode::Char(c)))
        .collect()
}

fn screen(app: &mut FoundryApp) -> String {
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..40)
        .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn settings_reply(config: FactoryConfig) -> Reply {
    Reply::Settings {
        config: Box::new(config),
        confirmed: false,
    }
}

#[tokio::test]
async fn the_overlay_edits_one_setting_at_a_time() {
    let mut app = FoundryApp::new(false);
    typed(&mut app, "/settings");
    assert_eq!(press(&mut app, KeyCode::Enter), vec![Action::OpenSettings]);
    app.reply(settings_reply(FactoryConfig::default()));
    let shown = screen(&mut app);
    for part in ["SETTINGS", "sign-in", "planner", "hotfixer", "max_workers"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }

    let set = |key: &str, value: &str| {
        vec![Action::SetSetting {
            key: key.into(),
            value: value.into(),
        }]
    };
    assert_eq!(press(&mut app, KeyCode::Right), set("sign_in", "bedrock"));
    for _ in 0..6 {
        press(&mut app, KeyCode::Down);
    }
    assert!(typed(&mut app, "12").is_empty());
    assert_eq!(press(&mut app, KeyCode::Enter), set("max_workers", "12"));

    press(&mut app, KeyCode::Esc);
    assert!(!screen(&mut app).contains("SETTINGS"));
}

#[tokio::test]
async fn an_unconfirmed_login_asks_for_the_word() {
    let mut app = FoundryApp::new(false);
    let config = FactoryConfig {
        sign_in: SignIn::Subscription,
        ..FactoryConfig::default()
    };
    app.reply(settings_reply(config));
    let shown = screen(&mut app);
    assert!(shown.contains("CONFIRM"), "{shown}");

    typed(&mut app, "confirm");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    for _ in 0..7 {
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "CONFIRM");
    assert_eq!(press(&mut app, KeyCode::Enter), vec![Action::ConfirmSignIn]);
}

#[test]
fn changes_made_at_the_same_time_are_all_kept() {
    let desk = Desk::new();
    let factory = desk.factory();
    for _ in 0..20 {
        fs::remove_file(factory.join(CONFIG_FILE)).unwrap();
        FactoryConfig::load(&factory, &Seed::default()).unwrap();
        std::thread::scope(|scope| {
            for (key, value) in [
                ("max_workers", "3"),
                ("ci_fix_cap", "4"),
                ("sign_in", "bedrock"),
                ("models.coder", "claude-opus-5-5"),
            ] {
                let factory = &factory;
                scope.spawn(move || FactoryConfig::set(factory, key, value).unwrap());
            }
        });
        let config = desk.config();
        assert_eq!((config.max_workers, config.ci_fix_cap), (3, 4));
        assert_eq!(config.sign_in, SignIn::Bedrock);
        assert_eq!(config.models.coder.as_deref(), Some("claude-opus-5-5"));
    }
}

#[test]
fn a_new_key_stays_above_the_commented_examples() {
    let desk = Desk::new();
    let path = desk.factory().join(CONFIG_FILE);
    fs::write(
        &path,
        "max_workers = 2\n\n# [staging]\n# health_url = \"https://x.test\"\n",
    )
    .unwrap();
    FactoryConfig::set(&desk.factory(), "sign_in", "vertex").unwrap();
    assert_eq!(
        desk.file(),
        "max_workers = 2\nsign_in = \"vertex\"\n\n# [staging]\n# health_url = \"https://x.test\"\n"
    );
    let uncommented = desk
        .file()
        .replace("# [", "[")
        .replace("# health", "health");
    assert!(FactoryConfig::parse(&uncommented).is_ok(), "{uncommented}");
}
