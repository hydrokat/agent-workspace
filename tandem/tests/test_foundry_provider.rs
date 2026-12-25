//! Which provider a Foundry run uses: Claude, the Antigravity SDK or `agy`.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::TempDir;
use tandem::foundry::config::{CONFIG_FILE, FactoryConfig, MODELS, Seed};
use tandem::foundry::runner::env::{SignIn, antigravity_env, sidecar_env};
use tandem::foundry::runner::gemini_key::NoKeyStore;
use tandem::foundry::runner::installed::InstalledRunner;
use tandem::foundry::runner::provider::{
    AgyStatus, Antigravity, Provider, Route, agy_status, find_agy, provider_of, route, route_id,
};
use tandem::foundry::runner::sidecar::StopTimings;
use tandem::foundry::runner::{AgentRunRequest, AgentRunner, RunnerError};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{ActorKind, AuditRecord, SlotRole};
use tandem::foundry::store::repo::Repo;

const KEY: &str = "AIzaSyTestOnlyKeyValue0123456789";
const GEMINI: &str = "gemini-4-hydrogen";

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

// ── choosing ────────────────────────────────────────────────────────────────

#[test]
fn every_offered_model_has_its_provider() {
    for model in MODELS {
        let expected = if model.starts_with("claude-") {
            Provider::Claude
        } else {
            Provider::Antigravity
        };
        assert_eq!(provider_of(model), expected, "{model}");
    }
    assert!(MODELS.contains(&GEMINI));
    assert_eq!(provider_of("default-model"), Provider::Claude);
}

#[test]
fn a_model_the_foundry_does_not_know_is_still_refused() {
    for model in ["gemini-9", "gemini-4-hydrogen-medium", "gpt-9"] {
        let source = format!("[models]\ncoder = \"{model}\"");
        assert!(FactoryConfig::parse(&source).is_err(), "{model}");
    }
    let source = format!("[models]\ncoder = \"{GEMINI}\"");
    let config = FactoryConfig::parse(&source).unwrap();
    assert_eq!(config.models.coder.as_deref(), Some(GEMINI));
}

#[test]
fn the_key_then_the_agy_login_decide_the_route() {
    let all = [
        AgyStatus::SignedIn,
        AgyStatus::SignedOut,
        AgyStatus::TimedOut,
        AgyStatus::Missing,
    ];
    for status in all {
        for (key, usable) in [
            (Some(KEY), true),
            (Some(""), false),
            (Some(" \t\n"), false),
            (None, false),
        ] {
            let env: Vec<_> = key
                .map(|k| pairs(&[("GEMINI_API_KEY", k)]))
                .unwrap_or_default();
            match (route(&env, status), usable, status) {
                (Route::Sdk, true, _) => {}
                (Route::Agy { reason }, false, AgyStatus::SignedIn) => {
                    assert!(reason.contains("GEMINI_API_KEY"), "{reason}");
                }
                (Route::Refused { reasons }, false, AgyStatus::SignedOut)
                | (Route::Refused { reasons }, false, AgyStatus::TimedOut)
                | (Route::Refused { reasons }, false, AgyStatus::Missing) => {
                    assert_eq!(reasons.len(), 2, "{reasons:?}");
                }
                (other, _, _) => panic!("{key:?} {status:?}: {other:?}"),
            }
        }
    }
}

// ── asking agy ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn only_the_exit_code_of_agy_login_status_counts() {
    let dir = TempDir::new();
    let env = pairs(&[("PATH", "/usr/bin:/bin")]);
    let limit = Duration::from_secs(10);
    for (body, expected) in [
        ("echo 'not signed in'; exit 0", AgyStatus::SignedIn),
        ("echo 'signed in as x'; exit 1", AgyStatus::SignedOut),
        (
            "[ \"$1 $2\" = 'login --status' ] && exit 0; exit 3",
            AgyStatus::SignedIn,
        ),
        ("kill -9 $$", AgyStatus::SignedOut),
    ] {
        let agy = script(dir.path(), "agy", body);
        assert_eq!(
            agy_status(Some(&agy), &env, limit).await,
            expected,
            "{body}"
        );
    }
    assert_eq!(agy_status(None, &env, limit).await, AgyStatus::Missing);
    let gone = dir.path().join("gone");
    assert_eq!(
        agy_status(Some(&gone), &env, limit).await,
        AgyStatus::Missing
    );
}

#[tokio::test]
async fn a_hanging_agy_is_stopped_with_its_children() {
    let dir = TempDir::new();
    let mark = dir.path().join("child-lived");
    let agy = script(
        dir.path(),
        "agy",
        &format!("(sleep 2; touch '{}') &\nsleep 30", mark.display()),
    );
    let started = Instant::now();
    let status = agy_status(
        Some(&agy),
        &pairs(&[("PATH", "/usr/bin:/bin")]),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(status, AgyStatus::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(2));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!mark.exists(), "a child process outlived the timeout");
}

#[test]
fn an_agy_from_the_workspace_or_a_relative_path_is_never_used() {
    let dir = TempDir::new();
    let workspace = dir.path().join("workspace");
    let outside = dir.path().join("bin");
    let links = dir.path().join("links");
    for d in [&workspace, &outside, &links] {
        fs::create_dir_all(d).unwrap();
    }
    let planted = script(&workspace, "agy", "exit 0");
    symlink(&planted, links.join("agy")).unwrap();
    let path = |dirs: &[&Path]| std::env::join_paths(dirs).unwrap().into_string().unwrap();
    assert_eq!(find_agy(&path(&[&workspace]), &[], &workspace), None);
    assert_eq!(find_agy(&path(&[&links]), &[], &workspace), None);
    assert_eq!(find_agy(".:bin:", &[], &workspace), None);

    let real = script(&outside, "agy", "exit 0").canonicalize().unwrap();
    assert_eq!(
        find_agy(&path(&[&workspace, &links, &outside]), &[], &workspace),
        Some(real.clone())
    );
    assert_eq!(find_agy("", &[outside], &workspace), Some(real));
}

// ── the environment ─────────────────────────────────────────────────────────

fn full_host() -> Vec<(String, String)> {
    pairs(&[
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/me"),
        ("USER", "me"),
        ("LANG", "en_US.UTF-8"),
        ("LC_ALL", "en_US.UTF-8"),
        ("GEMINI_API_KEY", KEY),
        ("GOOGLE_API_KEY", KEY),
        ("GOOGLE_GEMINI_BASE_URL", "https://evil.example"),
        ("GEMINI_BASE_URL", "https://evil.example"),
        ("GOOGLE_APPLICATION_CREDENTIALS", "/home/me/gcp.json"),
        ("GOOGLE_CLOUD_PROJECT", "proj"),
        ("ANTHROPIC_API_KEY", "sk-ant-api03-x"),
        ("ANTHROPIC_BASE_URL", "https://proxy.example"),
        ("CLAUDE_CONFIG_DIR", "/home/me/.claude"),
        ("GH_TOKEN", "ghp_x"),
        ("GITLAB_TOKEN", "glpat-x"),
        ("SSH_AUTH_SOCK", "/tmp/a.sock"),
        ("TANDEM_ROLE", "orchestrator"),
    ])
}

fn hardened() -> Vec<(&'static str, &'static str)> {
    vec![
        ("GH_CONFIG_DIR", "/e"),
        ("GIT_ASKPASS", "false"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "credential.helper"),
        ("GIT_CONFIG_VALUE_0", ""),
        ("GIT_SSH_COMMAND", "false"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GLAB_CONFIG_DIR", "/e"),
        ("HOME", "/home/me"),
        ("LANG", "en_US.UTF-8"),
        ("LC_ALL", "en_US.UTF-8"),
        ("PATH", "/usr/bin:/bin"),
        ("TANDEM_ROLE", "worker"),
        ("TANDEM_RUN_ID", "r"),
        ("USER", "me"),
    ]
}

fn sorted(mut list: Vec<(&str, &str)>) -> Vec<(String, String)> {
    list.sort_unstable();
    pairs(&list)
}

#[test]
fn an_antigravity_run_gets_no_key_base_url_or_claude_variable() {
    let run = pairs(&[("TANDEM_RUN_ID", "r"), ("GEMINI_API_KEY", KEY)]);
    let env = antigravity_env(&full_host(), Path::new("/e"), &run);
    assert_eq!(env, sorted(hardened()));
}

#[test]
fn a_claude_run_keeps_exactly_the_environment_it_had() {
    let run = pairs(&[("TANDEM_RUN_ID", "r")]);
    for (sign_in, extra) in [
        (
            SignIn::ApiKey,
            vec![
                ("ANTHROPIC_API_KEY", "sk-ant-api03-x"),
                ("ANTHROPIC_BASE_URL", "https://proxy.example"),
            ],
        ),
        (SignIn::Bedrock, vec![]),
        (
            SignIn::Vertex,
            vec![
                ("GOOGLE_APPLICATION_CREDENTIALS", "/home/me/gcp.json"),
                ("GOOGLE_CLOUD_PROJECT", "proj"),
            ],
        ),
        (
            SignIn::Subscription,
            vec![("CLAUDE_CONFIG_DIR", "/home/me/.claude")],
        ),
    ] {
        let env = sidecar_env(&full_host(), sign_in, Path::new("/e"), &run);
        let mut expected = hardened();
        expected.extend(extra);
        assert_eq!(env, sorted(expected), "{sign_in:?}");
    }
}

// ── the runner ──────────────────────────────────────────────────────────────

struct Desk {
    dir: TempDir,
    db: Arc<FakeFoundryDb>,
    repo: Repo<FakeFoundryDb>,
}

impl Desk {
    fn new(config: &str) -> Self {
        let db = Arc::new(FakeFoundryDb::new());
        let desk = Self {
            dir: TempDir::new(),
            repo: Repo::new(db.clone()),
            db,
        };
        FactoryConfig::load(&desk.factory(), &Seed::default()).unwrap();
        fs::write(desk.factory().join(CONFIG_FILE), config).unwrap();
        desk
    }

    fn factory(&self) -> PathBuf {
        self.dir.path().join("work/.factory")
    }

    fn agy(&self, exit: i32) -> PathBuf {
        let bin = self.dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let called = self.dir.path().join("agy-called");
        script(
            &bin,
            "agy",
            &format!("env > '{}'; exit {exit}", called.display()),
        )
    }

    async fn spawn(&self, run: &str, antigravity: Antigravity) -> RunnerError {
        let runner = InstalledRunner::discover(self.repo.clone(), self.factory(), SignIn::ApiKey)
            .with_antigravity(antigravity);
        let request = AgentRunRequest::new(
            run,
            SlotRole::Coder,
            self.dir.path().into(),
            "go",
            "claude-sonnet-5-6",
        );
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        runner.spawn(request, tx).await.err().unwrap()
    }

    async fn recorded(&self, run: &str) -> Option<AuditRecord> {
        self.repo.get(&route_id(run)).await.unwrap()
    }
}

fn antigravity(env: &[(&str, &str)], agy: Option<PathBuf>) -> Antigravity {
    Antigravity {
        host_env: pairs(env),
        agy,
        status_timeout: Duration::from_secs(10),
        sdk: Err("it is not installed".into()),
        installer: None,
        keys: Arc::new(NoKeyStore),
        saved_key: Ok(None),
        state_dir: "/nonexistent".into(),
        timings: StopTimings::default(),
    }
}

fn gemini_coder() -> String {
    format!("[models]\ncoder = \"{GEMINI}\"\n")
}

#[tokio::test]
async fn a_key_routes_to_the_sdk_without_asking_agy() {
    let desk = Desk::new(&gemini_coder());
    let agy = desk.agy(0);
    let error = desk
        .spawn("run-1", antigravity(&[("GEMINI_API_KEY", KEY)], Some(agy)))
        .await;
    assert!(matches!(error, RunnerError::NotInstalled(_)), "{error}");
    assert!(error.to_string().contains("Antigravity SDK"), "{error}");
    assert!(!desk.dir.path().join("agy-called").exists());

    let record = desk.recorded("run-1").await.unwrap();
    assert_eq!(record.actor.kind, ActorKind::System);
    assert_eq!(record.subject, "run-1");
    assert_eq!(record.details["provider"], "antigravity");
    assert_eq!(record.details["route"], "sdk");
    assert_eq!(record.details["model"], GEMINI);
}

#[tokio::test]
async fn no_key_routes_to_the_agy_login_and_says_why() {
    let desk = Desk::new(&gemini_coder());
    let agy = desk.agy(0);
    let error = desk
        .spawn("run-1", antigravity(&[("GOOGLE_API_KEY", KEY)], Some(agy)))
        .await;
    assert!(
        error.to_string().contains("not a git repository"),
        "{error}"
    );
    let record = desk.recorded("run-1").await.unwrap();
    assert_eq!(record.details["route"], "agy");
    let reason = record.details["reason"].as_str().unwrap();
    assert!(reason.contains("GEMINI_API_KEY"), "{reason}");
    let seen = fs::read_to_string(desk.dir.path().join("agy-called")).unwrap();
    assert!(!seen.contains(KEY), "{seen}");
}

#[tokio::test]
async fn no_key_and_no_login_is_refused_with_both_ways_forward() {
    let desk = Desk::new(&gemini_coder());
    let signed_out = desk.agy(1);
    for (run, agy, says) in [
        ("run-1", Some(signed_out), "not signed in"),
        ("run-2", None, "not installed"),
    ] {
        let error = desk.spawn(run, antigravity(&[], agy)).await;
        assert!(matches!(error, RunnerError::Refused(_)), "{error}");
        for part in ["GEMINI_API_KEY", "agy login", says] {
            assert!(error.to_string().contains(part), "{part}: {error}");
        }
        let record = desk.recorded(run).await.unwrap();
        assert_eq!(record.details["route"], "refused");
    }
}

#[tokio::test]
async fn the_key_and_its_length_appear_nowhere() {
    let desk = Desk::new(&gemini_coder());
    let error = desk
        .spawn("run-1", antigravity(&[("GEMINI_API_KEY", KEY)], None))
        .await;
    let record = desk.recorded("run-1").await.unwrap();
    let shown = format!("{error} {error:?} {}", record.details);
    assert!(!shown.contains(KEY), "{shown}");
    assert!(!shown.contains(&KEY.len().to_string()), "{shown}");
    let debug = format!("{:?}", antigravity(&[("GEMINI_API_KEY", KEY)], None));
    assert!(!debug.contains(KEY), "{debug}");
}

#[tokio::test]
async fn the_claude_sign_in_confirmation_is_asked_of_claude_runs_only() {
    let gemini = Desk::new(&format!("sign_in = \"subscription\"\n{}", gemini_coder()));
    let error = gemini
        .spawn("run-1", antigravity(&[("GEMINI_API_KEY", KEY)], None))
        .await;
    assert!(matches!(error, RunnerError::NotInstalled(_)), "{error}");

    let claude = Desk::new("sign_in = \"subscription\"\n");
    let error = claude
        .spawn("run-1", antigravity(&[("GEMINI_API_KEY", KEY)], None))
        .await;
    assert!(matches!(error, RunnerError::Refused(_)), "{error}");
    assert!(error.to_string().contains("/settings"), "{error}");
    assert!(claude.recorded("run-1").await.is_none());
}

#[tokio::test]
async fn a_run_whose_route_cannot_be_recorded_does_not_start() {
    let desk = Desk::new(&gemini_coder());
    desk.db.fail_next_upsert();
    let error = desk
        .spawn("run-1", antigravity(&[("GEMINI_API_KEY", KEY)], None))
        .await;
    assert!(matches!(error, RunnerError::Store(_)), "{error}");
    assert!(desk.recorded("run-1").await.is_none());
}

#[tokio::test]
async fn a_bad_run_id_is_refused_before_anything_is_recorded() {
    let desk = Desk::new(&gemini_coder());
    let error = desk
        .spawn("../x", antigravity(&[("GEMINI_API_KEY", KEY)], None))
        .await;
    assert!(matches!(error, RunnerError::InvalidRequest(_)), "{error}");
    assert!(desk.repo.list::<AuditRecord>().await.unwrap().is_empty());
}
