mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;

use common::TempDir;
use common::factory_fixture::user_caller;
use tandem::factory::broker::terms::AuthType;
use tandem::factory::events::read_all;
use tandem::factory::model::FactorySettings;
use tandem::factory::sdk::auth::{
    AuthError, ClaudeAuthMode, KeySource, SCRUBBED_KEY_VARS, SecretLookup, api_key_source_matches,
    auth_type_for_mode, host_env_violations, resolve_credential, session_env,
};
use tandem::factory::settings;
use tandem::factory::store::FactoryStore;

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

#[derive(Default)]
struct StubLookup {
    env: BTreeMap<String, String>,
    tmux: BTreeMap<String, String>,
    keychain: BTreeMap<String, Result<Option<String>, String>>,
    keychain_calls: RefCell<Vec<String>>,
}

impl SecretLookup for StubLookup {
    fn env(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn tmux_global_env(&self, name: &str) -> Option<String> {
        self.tmux.get(name).cloned()
    }
    fn keychain(&self, service: &str) -> Result<Option<String>, String> {
        self.keychain_calls.borrow_mut().push(service.to_string());
        self.keychain.get(service).cloned().unwrap_or(Ok(None))
    }
}

fn api_settings() -> FactorySettings {
    FactorySettings {
        claude_auth_mode: ClaudeAuthMode::ApiKey,
        ..FactorySettings::default()
    }
}

#[test]
fn defaults_keep_subscription_and_standard_names() {
    let s = FactorySettings::default();
    assert_eq!(s.claude_auth_mode, ClaudeAuthMode::Subscription);
    assert_eq!(s.claude_api_key_env, "ANTHROPIC_API_KEY");
    assert_eq!(
        s.claude_api_key_keychain_service,
        "tandem-anthropic-api-key"
    );
    let old: FactorySettings = serde_json::from_str("{}").unwrap();
    assert_eq!(old.claude_auth_mode, ClaudeAuthMode::Subscription);
}

#[test]
fn subscription_mode_needs_no_credential() {
    let lookup = StubLookup::default();
    assert!(
        resolve_credential(&FactorySettings::default(), &lookup)
            .unwrap()
            .is_none()
    );
    assert!(lookup.keychain_calls.borrow().is_empty());
}

#[test]
fn api_key_mode_reads_env_then_tmux_then_keychain() {
    let s = api_settings();
    let mut lookup = StubLookup::default();
    lookup.keychain.insert(
        "tandem-anthropic-api-key".to_string(),
        Ok(Some(format!("{KEY}-kc"))),
    );
    let (_, src) = resolve_credential(&s, &lookup).unwrap().unwrap();
    assert_eq!(
        src,
        KeySource::Keychain("tandem-anthropic-api-key".to_string())
    );

    lookup
        .tmux
        .insert("ANTHROPIC_API_KEY".to_string(), format!("{KEY}-tmux"));
    let (cred, src) = resolve_credential(&s, &lookup).unwrap().unwrap();
    assert_eq!(src, KeySource::TmuxEnv("ANTHROPIC_API_KEY".to_string()));
    assert_eq!(cred.expose(), format!("{KEY}-tmux"));

    lookup
        .env
        .insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    let (cred, src) = resolve_credential(&s, &lookup).unwrap().unwrap();
    assert_eq!(src, KeySource::Env("ANTHROPIC_API_KEY".to_string()));
    assert_eq!(cred.expose(), KEY);
    assert_eq!(src.describe(), "env ANTHROPIC_API_KEY");
}

#[test]
fn api_key_mode_without_key_fails_closed() {
    let err = resolve_credential(&api_settings(), &StubLookup::default()).unwrap_err();
    assert!(matches!(err, AuthError::KeyNotFound { .. }));
    let msg = err.to_string();
    assert!(
        msg.contains("ANTHROPIC_API_KEY") && msg.contains("tandem-anthropic-api-key"),
        "{msg}"
    );
}

#[test]
fn keychain_timeout_fails_closed() {
    let mut lookup = StubLookup::default();
    lookup.keychain.insert(
        "tandem-anthropic-api-key".to_string(),
        Err("security timed out after 5s".to_string()),
    );
    let err = resolve_credential(&api_settings(), &lookup).unwrap_err();
    assert!(matches!(err, AuthError::Keychain(_)), "{err}");
}

#[test]
fn malformed_keys_are_rejected() {
    for bad in [
        "short",
        "sk-ant-has space-abcdefghijklmnopqrstu",
        "sk-ant-\nabcdefghijklmnopqrstuvwx",
    ] {
        let mut lookup = StubLookup::default();
        lookup
            .env
            .insert("ANTHROPIC_API_KEY".to_string(), bad.to_string());
        let err = resolve_credential(&api_settings(), &lookup).unwrap_err();
        assert!(matches!(err, AuthError::MalformedKey(_)), "{bad:?}: {err}");
        assert!(
            !err.to_string().contains(bad.trim()),
            "error must not echo the key"
        );
    }
}

#[test]
fn credential_debug_is_redacted() {
    let mut lookup = StubLookup::default();
    lookup
        .env
        .insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    let (cred, _) = resolve_credential(&api_settings(), &lookup)
        .unwrap()
        .unwrap();
    assert_eq!(cred.expose(), KEY);
    let dbg = format!("{cred:?}");
    assert!(!dbg.contains(KEY), "{dbg}");
}

#[test]
fn session_env_injects_only_in_api_key_mode() {
    let mut lookup = StubLookup::default();
    lookup.env.insert("MY_KEY".to_string(), KEY.to_string());
    let s = FactorySettings {
        claude_api_key_env: "MY_KEY".to_string(),
        ..api_settings()
    };
    let (cred, _) = resolve_credential(&s, &lookup).unwrap().unwrap();
    let env = session_env(ClaudeAuthMode::ApiKey, Some(&cred));
    assert_eq!(env.get("ANTHROPIC_API_KEY").map(String::as_str), Some(KEY));
    assert_eq!(env.len(), 1);
    assert!(session_env(ClaudeAuthMode::Subscription, Some(&cred)).is_empty());
}

#[test]
fn subscription_mode_strips_inherited_api_key() {
    let mut host = BTreeMap::new();
    host.insert("PATH".to_string(), "/bin".to_string());
    assert!(host_env_violations(ClaudeAuthMode::Subscription, &host).is_empty());
    for var in SCRUBBED_KEY_VARS {
        let mut dirty = host.clone();
        dirty.insert(var.to_string(), "x".to_string());
        assert_eq!(
            host_env_violations(ClaudeAuthMode::Subscription, &dirty),
            vec![var.to_string()]
        );
    }
    let mut with_key = host.clone();
    with_key.insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    assert!(host_env_violations(ClaudeAuthMode::ApiKey, &with_key).is_empty());
}

#[test]
fn api_key_source_must_match_mode() {
    assert!(api_key_source_matches(
        ClaudeAuthMode::ApiKey,
        Some("ANTHROPIC_API_KEY")
    ));
    assert!(!api_key_source_matches(
        ClaudeAuthMode::ApiKey,
        Some("none")
    ));
    assert!(!api_key_source_matches(ClaudeAuthMode::ApiKey, None));
    assert!(api_key_source_matches(
        ClaudeAuthMode::Subscription,
        Some("none")
    ));
    assert!(api_key_source_matches(ClaudeAuthMode::Subscription, None));
    assert!(!api_key_source_matches(
        ClaudeAuthMode::Subscription,
        Some("ANTHROPIC_API_KEY")
    ));
}

#[test]
fn auth_type_for_mode_maps_to_terms_rows() {
    assert_eq!(
        auth_type_for_mode(ClaudeAuthMode::Subscription),
        AuthType::Subscription
    );
    assert_eq!(auth_type_for_mode(ClaudeAuthMode::ApiKey), AuthType::ApiKey);
}

#[test]
fn api_key_env_name_validated() {
    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    let caller = user_caller();
    for bad in ["PATH", "-x", "lowercase", &"A".repeat(65), "HOME", "A B"] {
        assert!(
            settings::set(&store, "claude_api_key_env", bad, "you", &caller).is_err(),
            "{bad}"
        );
    }
    for bad in ["-s", "a b", "", &"x".repeat(129), "../x"] {
        assert!(
            settings::set(
                &store,
                "claude_api_key_keychain_service",
                bad,
                "you",
                &caller
            )
            .is_err(),
            "{bad:?}"
        );
    }
    assert!(settings::set(&store, "claude_auth_mode", "root", "you", &caller).is_err());
    let ok = settings::set(
        &store,
        "claude_api_key_env",
        "MY_ANTHROPIC_KEY",
        "you",
        &caller,
    )
    .unwrap();
    assert_eq!(ok.settings.claude_api_key_env, "MY_ANTHROPIC_KEY");
}

#[test]
fn auth_mode_change_audited() {
    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    let r = settings::set(
        &store,
        "claude_auth_mode",
        "api_key",
        "alice",
        &user_caller(),
    )
    .unwrap();
    assert_eq!(r.settings.claude_auth_mode, ClaudeAuthMode::ApiKey);
    assert_eq!(r.old_value, serde_json::json!("subscription"));
    let events = read_all(&store.root.join("events.jsonl")).unwrap().events;
    let last = events.last().unwrap();
    let raw = serde_json::to_string(last).unwrap();
    assert!(
        raw.contains("claude_auth_mode") && raw.contains("alice"),
        "{raw}"
    );
}

#[test]
fn api_key_never_in_settings_file() {
    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    settings::set(
        &store,
        "claude_auth_mode",
        "api_key",
        "alice",
        &user_caller(),
    )
    .unwrap();
    assert!(settings::set(&store, "claude_api_key", KEY, "alice", &user_caller()).is_err());
    let raw = std::fs::read_to_string(store.root.join("settings.json")).unwrap();
    assert!(!raw.contains("sk-ant"), "{raw}");
}

fn claude_item(signed_in: bool, method: Option<&str>) -> tandem::factory::login::LoginStatusItem {
    tandem::factory::login::LoginStatusItem {
        cli: "claude".to_string(),
        installed: true,
        version: "2.1.341".to_string(),
        signed_in,
        method: method.map(str::to_string),
        ready: signed_in,
        has_login_command: true,
        login_hint: None,
        error: None,
    }
}

#[test]
fn worker_risk_follows_configured_auth_mode() {
    use tandem::factory::auth_risk::{factory_worker_method, risk_report};
    use tandem::factory::broker::terms::PROVIDER_TERMS;

    let api = api_settings();
    assert_eq!(
        factory_worker_method("claude", Some(AuthType::Subscription), &api),
        Some(AuthType::ApiKey)
    );
    assert_eq!(
        factory_worker_method("opencode", Some(AuthType::Subscription), &api),
        Some(AuthType::Subscription)
    );

    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    settings::set(
        &store,
        "claude_auth_mode",
        "api_key",
        "alice",
        &user_caller(),
    )
    .unwrap();
    let rows = risk_report(
        &store,
        &[claude_item(false, None)],
        "2026-12-10",
        PROVIDER_TERMS,
    );
    assert_eq!(rows[0].method, "api-key");
    assert!(rows[0].signed_in, "API-key mode needs no interactive login");

    settings::set(
        &store,
        "claude_auth_mode",
        "subscription",
        "alice",
        &user_caller(),
    )
    .unwrap();
    let rows = risk_report(
        &store,
        &[claude_item(true, Some("claude.ai"))],
        "2026-12-10",
        PROVIDER_TERMS,
    );
    assert_eq!(rows[0].method, "subscription");
}

#[test]
fn auth_status_reports_presence_never_the_key() {
    use tandem::factory::sdk::auth::claude_auth_status;

    let sub = claude_auth_status(&FactorySettings::default(), &StubLookup::default());
    assert_eq!(sub.mode, ClaudeAuthMode::Subscription);
    assert_eq!(sub.key_present, None);

    let missing = claude_auth_status(&api_settings(), &StubLookup::default());
    assert_eq!(missing.key_present, Some(false));
    assert!(
        missing
            .error
            .as_deref()
            .unwrap()
            .contains("ANTHROPIC_API_KEY")
    );

    let mut lookup = StubLookup::default();
    lookup
        .tmux
        .insert("ANTHROPIC_API_KEY".to_string(), KEY.to_string());
    let found = claude_auth_status(&api_settings(), &lookup);
    assert_eq!(found.key_present, Some(true));
    assert_eq!(
        found.key_source.as_deref(),
        Some("tandem session env ANTHROPIC_API_KEY")
    );
    let json = serde_json::to_string(&found).unwrap();
    assert!(!json.contains(KEY), "{json}");
    assert!(json.contains("\"mode\":\"api_key\""), "{json}");
}

#[test]
fn worker_env_never_carries_key_vars() {
    use tandem::factory::worker::env::build_env;
    let mut parent = BTreeMap::new();
    parent.insert("PATH".to_string(), "/bin".to_string());
    for var in SCRUBBED_KEY_VARS {
        parent.insert(var.to_string(), "secret".to_string());
    }
    let mut factory = BTreeMap::new();
    factory.insert("TANDEM_API_KEY".to_string(), "secret".to_string());
    factory.insert("TANDEM_ROLE".to_string(), "worker".to_string());
    let env = build_env("claude", &parent, &factory);
    assert!(
        host_env_violations(ClaudeAuthMode::Subscription, &env).is_empty(),
        "{env:?}"
    );
    assert!(!env.values().any(|v| v == "secret"), "{env:?}");
    assert_eq!(env.get("TANDEM_ROLE").map(String::as_str), Some("worker"));
}

#[test]
fn risk_covers_both_the_orchestrator_login_and_the_worker_mode() {
    use tandem::factory::auth_risk::{risk_report, risk_views};
    use tandem::factory::broker::terms::PROVIDER_TERMS;

    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    let cases = [
        ("api_key", "claude.ai", "risky", "ok"),
        ("subscription", "apiKey", "ok", "risky"),
    ];
    for (mode, login, orchestrator, workers) in cases {
        settings::set(&store, "claude_auth_mode", mode, "alice", &user_caller()).unwrap();
        let items = [claude_item(true, Some(login))];
        let views = risk_views(&store, &items, "2026-12-10", PROVIDER_TERMS);
        assert_eq!(views.login[0].risk.as_deref(), Some(orchestrator), "{mode}");
        assert_eq!(views.workers[0].risk.as_deref(), Some(workers), "{mode}");

        let rows = risk_report(&store, &items, "2026-12-10", PROVIDER_TERMS);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].risk.as_deref(), Some("risky"), "{mode}");
        assert_eq!(rows[0].method, "subscription", "{mode}");
    }
}
