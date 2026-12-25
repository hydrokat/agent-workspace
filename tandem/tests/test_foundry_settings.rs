//! `/settings`: what may be written to `.factory/config.toml`, the sign-in that
//! needs the user's word before an agent starts, and each role's model.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::antigravity_setup::{Installed, Installer};
use tandem::foundry::config::{CONFIG_FILE, FactoryConfig, MODELS, Seed};
use tandem::foundry::orchestrator::planner::PlannerConfig;
use tandem::foundry::runner::agy::{AgyPermissions, allowed_permissions};
use tandem::foundry::runner::antigravity_status::AntigravityStatus;
use tandem::foundry::runner::env::SignIn;
use tandem::foundry::runner::gemini_key::{GeminiKey, KeySource, KeyStore, NoKeyStore};
use tandem::foundry::runner::installed::InstalledRunner;
use tandem::foundry::runner::provider::{Antigravity, Provider, record_route};
use tandem::foundry::runner::session::RunnerConfig;
use tandem::foundry::runner::settings::{Confirmation, apply_settings};
use tandem::foundry::runner::sidecar::{SidecarCommand, StopTimings};
use tandem::foundry::runner::{AgentRunRequest, AgentRunner, RunnerError};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{AuditRecord, SlotRole};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Confirmed, Executor, Reply};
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
            .execute(Action::Confirm(Confirmation::SignIn(SignIn::Subscription)))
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

    desk.executor(false)
        .execute(Action::Confirm(Confirmation::SignIn(SignIn::Subscription)))
        .await;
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
        confirmed: Confirmed::default(),
    }
}

#[tokio::test]
async fn the_overlay_edits_one_setting_at_a_time() {
    let mut app = FoundryApp::new(false);
    typed(&mut app, "/settings");
    assert_eq!(press(&mut app, KeyCode::Enter), vec![Action::OpenSettings]);
    app.reply(settings_reply(FactoryConfig::default()));
    assert_eq!(app.take_actions(), [Action::AntigravityStatus]);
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
    for _ in 0..10 {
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
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        vec![Action::Confirm(Confirmation::SignIn(SignIn::Subscription))]
    );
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

// ── Gemini roles ────────────────────────────────────────────────────────────

const KEY: &str = "AQ.TestOnly_TestOnly-TestOnly0123456789";

#[derive(Default)]
struct Drawer {
    key: Mutex<Option<GeminiKey>>,
    locked: bool,
}

impl KeyStore for Drawer {
    fn read(&self) -> Result<Option<GeminiKey>, String> {
        if self.locked {
            return Err("it is locked".into());
        }
        Ok(self.key.lock().unwrap().clone())
    }

    fn save(&self, key: &GeminiKey) -> Result<(), String> {
        *self.key.lock().unwrap() = Some(key.clone());
        Ok(())
    }

    fn remove(&self) -> Result<(), String> {
        *self.key.lock().unwrap() = None;
        Ok(())
    }
}

fn command(program: &str) -> SidecarCommand {
    SidecarCommand {
        program: program.into(),
        args: Vec::new(),
    }
}

/// Everything there, no key, and an `agy` whose login check ends with `agy_exit`.
fn antigravity(desk: &Desk, keys: Drawer, agy_exit: u8) -> Antigravity {
    let agy = desk.dir.path().join("agy");
    fs::write(&agy, format!("#!/bin/sh\nexit {agy_exit}\n")).unwrap();
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o755)).unwrap();
    Antigravity {
        host_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        keys: Arc::new(keys),
        saved_key: Ok(None),
        agy: Some(agy),
        status_timeout: Duration::from_secs(10),
        sdk: Ok(command("sdk")),
        installer: None,
        state_dir: desk.dir.path().join("state"),
        timings: StopTimings::default(),
    }
}

async fn status(desk: &Desk, antigravity: &Antigravity) -> AntigravityStatus {
    let executor = desk.executor(false).with_antigravity(antigravity.clone());
    match executor.execute(Action::AntigravityStatus).await.remove(0) {
        Reply::Antigravity(status) => status,
        other => panic!("{other:?}"),
    }
}

async fn route(desk: &Desk, run: &str, route: &str, reason: &str) {
    let mut request = desk.request(SlotRole::Coder);
    request.run_id = run.into();
    record_route(&desk.repo, &request, Provider::Antigravity, route, reason)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
}

#[tokio::test]
async fn the_key_is_saved_used_and_removed_without_being_shown() {
    let desk = Desk::new();
    desk.set("models.coder", "gemini-helium").await;
    let antigravity = antigravity(&desk, Drawer::default(), 0);
    let executor = desk.executor(false).with_antigravity(antigravity.clone());
    assert_eq!(status(&desk, &antigravity).await.key, KeySource::NotSet);

    let action = Action::SaveGeminiKey(GeminiKey::parse(&format!(" {KEY}\n")).unwrap());
    assert!(!format!("{action:?}").contains("TestOnly"), "{action:?}");
    let reply = executor.execute(action).await.remove(0);
    assert!(matches!(reply, Reply::Settings { .. }), "{reply:?}");
    let ready = antigravity.ready(|_| {}).await;
    assert_eq!(ready.key(), Some(KEY));
    let shown = status(&desk, &antigravity).await;
    assert_eq!(shown.key, KeySource::Saved);
    assert_eq!(shown.text, "Antigravity SDK (API key)");

    let traces = format!(
        "{:?} {shown:?} {ready:?} {}",
        desk.audited().await,
        desk.file()
    );
    assert!(!traces.contains("TestOnly"), "{traces}");
    executor.execute(Action::RemoveGeminiKey).await;
    assert_eq!(antigravity.ready(|_| {}).await.key(), None);
    let done: Vec<String> = desk
        .audited()
        .await
        .into_iter()
        .filter(|a| a.action == "settings.antigravity_key")
        .map(|a| a.subject)
        .collect();
    assert_eq!(done.len(), 2, "{done:?}");
}

#[tokio::test]
async fn the_saved_key_comes_before_the_environment() {
    let desk = Desk::new();
    let mut from_env = antigravity(&desk, Drawer::default(), 0);
    from_env
        .host_env
        .push(("GEMINI_API_KEY".into(), "from-the-environment".into()));
    let ready = from_env.ready(|_| {}).await;
    assert_eq!(ready.key(), Some("from-the-environment"));
    assert_eq!(ready.key_source(), KeySource::Environment);
    from_env.keys.save(&GeminiKey::parse(KEY).unwrap()).unwrap();
    assert_eq!(from_env.ready(|_| {}).await.key(), Some(KEY));
}

#[tokio::test]
async fn a_locked_keychain_stops_the_run_instead_of_changing_who_pays() {
    let desk = Desk::new();
    desk.set("models.coder", "gemini-helium").await;
    let locked = Drawer {
        locked: true,
        ..Drawer::default()
    };
    let antigravity = antigravity(&desk, locked, 0);
    assert!(
        status(&desk, &antigravity)
            .await
            .text
            .contains("could not be read")
    );
    let runner = InstalledRunner::discover(desk.repo.clone(), desk.factory(), SignIn::ApiKey)
        .with_antigravity(antigravity);
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let error = runner
        .spawn(desk.request(SlotRole::Coder), tx)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("it is locked"), "{error}");
}

#[test]
fn only_a_key_shaped_text_is_saved() {
    for wrong in [
        "",
        "  ",
        "short",
        "AIza with spaces in the middle",
        "AIza\"; rm -rf ~; echo \"0123456",
    ] {
        assert!(GeminiKey::parse(wrong).is_err(), "{wrong}");
    }
    let why = GeminiKey::parse("AIzaTestOnly$TestOnly$TestOnly").unwrap_err();
    assert!(!why.contains("TestOnly"), "{why}");
    let why = NoKeyStore
        .save(&GeminiKey::parse(KEY).unwrap())
        .unwrap_err();
    assert!(why.contains("GEMINI_API_KEY"), "{why}");
}

#[tokio::test]
async fn the_status_says_what_the_next_run_does() {
    let desk = Desk::new();
    let ready = antigravity(&desk, Drawer::default(), 0);
    assert_eq!(status(&desk, &ready).await.text, "not used");

    desk.set("models.coder", "gemini-helium").await;
    assert_eq!(status(&desk, &ready).await.text, "agy (your login)");
    let signed_out = antigravity(&desk, Drawer::default(), 1);
    let text = status(&desk, &signed_out).await.text;
    assert!(
        text.contains("not signed in") && text.contains("agy login"),
        "{text}"
    );
    let mut missing = signed_out.clone();
    missing.agy = None;
    assert!(status(&desk, &missing).await.text.contains("not installed"));

    ready.keys.save(&GeminiKey::parse(KEY).unwrap()).unwrap();
    route(&desk, "run-1", "sdk", "a Gemini API key is set").await;
    assert_eq!(
        status(&desk, &ready).await.text,
        "Antigravity SDK (API key)"
    );
    route(
        &desk,
        "run-2",
        "agy",
        "the API key was rejected; sandboxed permissions",
    )
    .await;
    let text = status(&desk, &ready).await.text;
    assert_eq!(text, "agy (your login): the API key was rejected");
    let executor = desk.executor(false).with_antigravity(ready.clone());
    executor
        .execute(Action::SaveGeminiKey(GeminiKey::parse(KEY).unwrap()))
        .await;
    assert_eq!(
        status(&desk, &ready).await.text,
        "Antigravity SDK (API key)"
    );

    ready.keys.remove().unwrap();
    antigravity(&desk, Drawer::default(), 0);
    desk.set("models.planner", "gemini-4-carbon").await;
    let text = status(&desk, &ready).await.text;
    assert!(text.contains("The planner cannot use agy"), "{text}");
}

#[tokio::test]
async fn an_install_is_shown_and_can_be_tried_again() {
    let desk = Desk::new();
    let tries = Arc::new(Mutex::new(0));
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (counted, wait) = (tries.clone(), Mutex::new(wait));
    let mut antigravity = antigravity(&desk, Drawer::default(), 0);
    antigravity.agy = None;
    antigravity.installer = Some(Arc::new(Installer::new(move |report| {
        report("getting agy");
        *counted.lock().unwrap() += 1;
        wait.lock().unwrap().recv().unwrap();
        Installed {
            sdk: Err("not needed".into()),
            agy: Err("no network".into()),
        }
    })));
    let executor = desk.executor(false).with_antigravity(antigravity.clone());
    let until = async |want: &str| {
        for _ in 0..200 {
            let now = status(&desk, &antigravity).await;
            if now.text.contains(want) {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {want}: {:?}", status(&desk, &antigravity).await);
    };
    let coder = Action::SetSetting {
        key: "models.coder".into(),
        value: "gemini-helium".into(),
    };
    executor.execute(coder).await;
    assert!(until("installing: getting agy").await.installing);
    go.send(()).unwrap();
    assert!(
        until("install failed")
            .await
            .text
            .contains("Enter tries again")
    );
    executor.execute(Action::InstallAntigravity).await;
    until("installing").await;
    go.send(()).unwrap();
    until("install failed").await;
    assert_eq!(*tries.lock().unwrap(), 2);
}

#[tokio::test]
async fn agy_permissions_hold_only_while_confirmed() {
    use AgyPermissions::{Auto, Sandboxed, Skip};
    let desk = Desk::new();
    let holds = async |mode| allowed_permissions(&desk.repo, mode).await.unwrap();
    desk.set("agy_permissions", "auto").await;
    assert_eq!(holds(Auto).await, Sandboxed);
    let confirm = Action::Confirm(Confirmation::AgyPermissions(Auto));
    refusal(desk.executor(true).execute(confirm.clone()).await.remove(0));
    assert_eq!(holds(Auto).await, Sandboxed, "an agent confirmed it");
    desk.executor(false).execute(confirm).await;
    assert_eq!((holds(Auto).await, holds(Skip).await), (Auto, Sandboxed));

    desk.set("agy_permissions", "sandboxed").await;
    desk.set("agy_permissions", "auto").await;
    assert_eq!(holds(Auto).await, Sandboxed, "going back withdraws it");
}

#[tokio::test]
async fn an_agent_can_neither_save_nor_remove_the_key() {
    let desk = Desk::new();
    let antigravity = antigravity(&desk, Drawer::default(), 0);
    let key = GeminiKey::parse(KEY).unwrap();
    antigravity.keys.save(&key).unwrap();
    for action in [Action::SaveGeminiKey(key), Action::RemoveGeminiKey] {
        let executor = desk.executor(true).with_antigravity(antigravity.clone());
        refusal(executor.execute(action).await.remove(0));
    }
    assert_eq!(antigravity.ready(|_| {}).await.key(), Some(KEY));
}

fn drawn(app: &mut FoundryApp, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn overlay(mode: AgyPermissions, text: &str, key: KeySource) -> FoundryApp {
    let mut app = FoundryApp::new(false);
    app.reply(settings_reply(FactoryConfig {
        agy_permissions: mode,
        ..FactoryConfig::default()
    }));
    assert_eq!(app.take_actions(), [Action::AntigravityStatus]);
    app.reply(Reply::Antigravity(AntigravityStatus {
        text: text.into(),
        key,
        installing: text.starts_with("installing"),
    }));
    app
}

fn go_to(app: &mut FoundryApp, row: usize) {
    for _ in 0..row {
        press(app, KeyCode::Down);
    }
}

#[tokio::test]
async fn each_antigravity_state_is_readable_in_wide_and_narrow_windows() {
    let texts = [
        "not used",
        "installing: Python 3.13",
        "install failed: no network. Enter tries again",
        "Antigravity SDK (API key)",
        "agy (your login): the API key was rejected",
        "not signed in: set the Gemini API key here, or run `agy login`",
    ];
    for (width, height) in [(120, 40), (44, 40)] {
        for text in texts {
            let mut app = overlay(AgyPermissions::Sandboxed, text, KeySource::NotSet);
            go_to(&mut app, 7);
            let shown = drawn(&mut app, width, height);
            for word in text.split_whitespace() {
                assert!(shown.contains(word), "{width}: {word}: {shown}");
            }
            assert!(
                shown.contains("Gemini API key") && shown.contains("not set"),
                "{shown}"
            );
        }
    }
}

#[tokio::test]
async fn the_key_is_typed_without_being_drawn() {
    let mut app = overlay(AgyPermissions::Sandboxed, "not used", KeySource::NotSet);
    go_to(&mut app, 6);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&mut app).contains("Type or paste the key first"));
    assert!(typed(&mut app, KEY).is_empty());
    let shown = screen(&mut app);
    assert!(shown.contains("39 characters typed"), "{shown}");
    assert!(shown.contains("paid Gemini API"), "{shown}");
    assert!(
        !shown.contains("TestOnly") && !shown.contains("AQ."),
        "{shown}"
    );
    let key = GeminiKey::parse(KEY).unwrap();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        [Action::SaveGeminiKey(key)]
    );
    assert_eq!(press(&mut app, KeyCode::Delete), [Action::RemoveGeminiKey]);

    typed(&mut app, "half-a-key");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert!(
        !screen(&mut app).contains("typed_"),
        "a left row forgets the text"
    );
}

#[tokio::test]
async fn each_risky_permission_shows_its_own_warning_before_it_is_confirmed() {
    for (mode, says) in [
        (AgyPermissions::Auto, "overwrote files"),
        (AgyPermissions::Skip, "no sandbox"),
    ] {
        let mut app = overlay(mode, "agy (your login)", KeySource::NotSet);
        go_to(&mut app, 8);
        let shown = screen(&mut app);
        assert!(
            shown.contains(says) && shown.contains("not confirmed"),
            "{shown}"
        );

        typed(&mut app, "CONFIRM");
        drawn(&mut app, 30, 40);
        assert!(
            press(&mut app, KeyCode::Enter).is_empty(),
            "too narrow to read"
        );
        drawn(&mut app, 60, 5);
        assert!(
            press(&mut app, KeyCode::Enter).is_empty(),
            "too low to read"
        );
        drawn(&mut app, 60, 12);
        let confirm = Action::Confirm(Confirmation::AgyPermissions(mode));
        assert_eq!(press(&mut app, KeyCode::Enter), [confirm]);
    }
}

#[tokio::test]
async fn confirm_typed_in_the_chat_confirms_nothing() {
    let mut app = FoundryApp::new(false);
    typed(&mut app, "CONFIRM");
    let actions = press(&mut app, KeyCode::Enter);
    assert!(
        !actions.iter().any(|a| matches!(a, Action::Confirm(_))),
        "{actions:?}"
    );
}

#[tokio::test]
async fn a_running_install_is_asked_about_again() {
    let mut app = overlay(
        AgyPermissions::Sandboxed,
        "installing: uv",
        KeySource::NotSet,
    );
    let asked = |app: &mut FoundryApp| {
        (0..20).for_each(|_| app.tick());
        app.take_actions().contains(&Action::AntigravityStatus)
    };
    assert!(asked(&mut app));
    let mut idle = overlay(AgyPermissions::Sandboxed, "not used", KeySource::NotSet);
    assert!(!asked(&mut idle));
}

/// In a keychain file of its own, never the user's.
#[cfg(target_os = "macos")]
#[test]
fn the_keychain_saves_replaces_and_removes_the_key() {
    use tandem::factory::broker::keychain::KeychainItem;
    let dir = TempDir::new();
    let file = dir.path().join("test.keychain-db");
    let security = |args: &[&str]| {
        let done = std::process::Command::new("/usr/bin/security")
            .args(args)
            .arg(&file)
            .status()
            .unwrap();
        assert!(done.success(), "{args:?}");
    };
    security(&["create-keychain", "-p", "test"]);
    let item = KeychainItem::new("tandem-test-gemini-key").in_keychain(file.clone());
    assert_eq!(item.read().unwrap(), None);
    item.remove().unwrap();
    for key in [KEY, "AIzaTestOnlyTestOnlyTestOnly0123456789"] {
        item.save(key).unwrap();
        assert_eq!(item.read().unwrap().as_deref(), Some(key));
    }
    assert!(item.save("two words").is_err());
    assert!(item.save("x\ndelete-keychain").is_err());
    item.remove().unwrap();
    assert_eq!(item.read().unwrap(), None);
    security(&["delete-keychain"]);
}

#[tokio::test]
async fn auto_merge_is_off_until_its_warning_is_accepted() {
    let mut app = overlay(AgyPermissions::Sandboxed, "not used", KeySource::NotSet);
    go_to(&mut app, 9);
    assert!(screen(&mut app).contains("Auto-merge        off"));
    let on = |value: &str| Action::SetSetting {
        key: "auto_merge".into(),
        value: value.into(),
    };
    assert_eq!(press(&mut app, KeyCode::Right), [on("on")]);

    app.reply(settings_reply(FactoryConfig {
        auto_merge: true,
        ..FactoryConfig::default()
    }));
    app.take_actions();
    let shown = screen(&mut app);
    assert!(shown.contains("not confirmed, so off"), "{shown}");
    assert!(shown.contains("green on the reviewed commit"), "{shown}");
    typed(&mut app, "confirm");
    assert!(press(&mut app, KeyCode::Enter).is_empty(), "the wrong word");
    for _ in 0..7 {
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "CONFIRM");
    let confirm = Action::Confirm(Confirmation::AutoMerge);
    assert_eq!(press(&mut app, KeyCode::Enter), [confirm]);
    assert_eq!(press(&mut app, KeyCode::Left), [on("off")]);
}
