use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::factory::broker::terms::AuthType;
use crate::factory::model::FactorySettings;
use crate::tmux::TmuxClient;

/// Variables that would make the `claude` CLI use something other than the user's
/// subscription login. They must never reach a subscription-mode session.
pub const SCRUBBED_KEY_VARS: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
];
pub const CLI_KEY_VAR: &str = "ANTHROPIC_API_KEY";
pub const DEFAULT_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub const DEFAULT_KEYCHAIN_SERVICE: &str = "tandem-anthropic-api-key";
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);
const RESERVED_ENV_NAMES: [&str; 8] = [
    "PATH", "HOME", "SHELL", "USER", "TERM", "PWD", "TMPDIR", "LANG",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeAuthMode {
    #[default]
    Subscription,
    ApiKey,
}

impl ClaudeAuthMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "subscription" => Some(Self::Subscription),
            "api_key" | "api-key" => Some(Self::ApiKey),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::ApiKey => "api_key",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Subscription => "Subscription",
            Self::ApiKey => "API key",
        }
    }
}

pub fn auth_type_for_mode(mode: ClaudeAuthMode) -> AuthType {
    match mode {
        ClaudeAuthMode::Subscription => AuthType::Subscription,
        ClaudeAuthMode::ApiKey => AuthType::ApiKey,
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error(
        "Claude API key not found: set env {env_name} before starting tandem or add a keychain item with service {service}"
    )]
    KeyNotFound { env_name: String, service: String },
    #[error("Claude API key from {0} is malformed")]
    MalformedKey(String),
    #[error("keychain lookup failed: {0}")]
    Keychain(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Credential(String);

impl Credential {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential(***)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Env(String),
    TmuxEnv(String),
    Keychain(String),
}

impl KeySource {
    pub fn describe(&self) -> String {
        match self {
            Self::Env(n) => format!("env {n}"),
            Self::TmuxEnv(n) => format!("tandem session env {n}"),
            Self::Keychain(s) => format!("keychain {s}"),
        }
    }
}

pub trait SecretLookup {
    fn env(&self, name: &str) -> Option<String>;
    fn tmux_global_env(&self, name: &str) -> Option<String>;
    fn keychain(&self, service: &str) -> Result<Option<String>, String>;
}

pub fn is_valid_key_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 64
        && !RESERVED_ENV_NAMES.contains(&name)
        && !name.starts_with("TANDEM_")
}

pub fn is_valid_keychain_service(service: &str) -> bool {
    let mut chars = service.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && service.len() <= 128
        && !service.contains("..")
}

fn checked_key(raw: String, source: &KeySource) -> Result<Credential, AuthError> {
    let key = raw.trim_end_matches(['\n', '\r']).to_string();
    let ok = (20..=512).contains(&key.len())
        && key
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '\\' | '`' | '$'));
    if ok {
        Ok(Credential(key))
    } else {
        Err(AuthError::MalformedKey(source.describe()))
    }
}

/// `Ok(None)` in subscription mode. In API-key mode the first non-empty source wins:
/// tandem's env, the tandem tmux session's global env, then the macOS keychain.
pub fn resolve_credential(
    settings: &FactorySettings,
    lookup: &dyn SecretLookup,
) -> Result<Option<(Credential, KeySource)>, AuthError> {
    if settings.claude_auth_mode == ClaudeAuthMode::Subscription {
        return Ok(None);
    }
    let env_name = settings.claude_api_key_env.as_str();
    let service = settings.claude_api_key_keychain_service.as_str();
    let present = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    if let Some(v) = present(lookup.env(env_name)) {
        let src = KeySource::Env(env_name.to_string());
        return checked_key(v, &src).map(|c| Some((c, src)));
    }
    if let Some(v) = present(lookup.tmux_global_env(env_name)) {
        let src = KeySource::TmuxEnv(env_name.to_string());
        return checked_key(v, &src).map(|c| Some((c, src)));
    }
    if let Some(v) = present(lookup.keychain(service).map_err(AuthError::Keychain)?) {
        let src = KeySource::Keychain(service.to_string());
        return checked_key(v, &src).map(|c| Some((c, src)));
    }
    Err(AuthError::KeyNotFound {
        env_name: env_name.to_string(),
        service: service.to_string(),
    })
}

pub fn session_env(
    mode: ClaudeAuthMode,
    credential: Option<&Credential>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if mode == ClaudeAuthMode::ApiKey
        && let Some(c) = credential
    {
        env.insert(CLI_KEY_VAR.to_string(), c.expose().to_string());
    }
    env
}

/// The SDK child inherits the host's whole environment, so a subscription session is
/// refused when the host itself carries any credential override.
pub fn host_env_violations(
    mode: ClaudeAuthMode,
    host_env: &BTreeMap<String, String>,
) -> Vec<String> {
    if mode == ClaudeAuthMode::ApiKey {
        return Vec::new();
    }
    SCRUBBED_KEY_VARS
        .iter()
        .filter(|v| host_env.contains_key(**v))
        .map(|v| v.to_string())
        .collect()
}

/// Checks the `apiKeySource` the CLI reports at session init against the chosen mode.
pub fn api_key_source_matches(mode: ClaudeAuthMode, reported: Option<&str>) -> bool {
    let reported = reported.map(str::trim).filter(|s| !s.is_empty());
    match mode {
        ClaudeAuthMode::ApiKey => reported.is_some_and(|s| s != "none"),
        ClaudeAuthMode::Subscription => reported.is_none_or(|s| s == "none"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeAuthStatus {
    pub mode: ClaudeAuthMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ClaudeAuthStatus {
    pub fn summary(&self) -> String {
        match (self.mode, self.key_present, &self.key_source, &self.error) {
            (ClaudeAuthMode::Subscription, ..) => "Factory auth: subscription".to_string(),
            (_, Some(true), Some(src), _) => format!("Factory auth: API key (from {src})"),
            (_, _, _, Some(err)) => format!("Factory auth: API key — {err}"),
            _ => "Factory auth: API key — not found".to_string(),
        }
    }
}

pub fn claude_auth_status(
    settings: &FactorySettings,
    lookup: &dyn SecretLookup,
) -> ClaudeAuthStatus {
    let mode = settings.claude_auth_mode;
    let mut status = ClaudeAuthStatus {
        mode,
        key_present: None,
        key_source: None,
        error: None,
    };
    if mode == ClaudeAuthMode::ApiKey {
        match resolve_credential(settings, lookup) {
            Ok(Some((_, src))) => {
                status.key_present = Some(true);
                status.key_source = Some(src.describe());
            }
            Ok(None) => status.key_present = Some(false),
            Err(e) => {
                status.key_present = Some(false);
                status.error = Some(e.to_string());
            }
        }
    }
    status
}

pub struct HostSecretLookup {
    tmux: Option<TmuxClient>,
}

impl HostSecretLookup {
    pub fn new(tmux: Option<TmuxClient>) -> Self {
        Self { tmux }
    }

    pub fn for_workspace(workspace: &std::path::Path) -> Self {
        Self::new(Some(TmuxClient::new(
            crate::tmux::client::socket_for(workspace),
            None,
        )))
    }
}

impl SecretLookup for HostSecretLookup {
    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn tmux_global_env(&self, name: &str) -> Option<String> {
        let tmux = self.tmux.as_ref()?;
        let res = tmux.run(&["show-environment", "-g", name]).ok()?;
        if res.code != 0 {
            return None;
        }
        let line = res.out.lines().next()?;
        line.strip_prefix(&format!("{name}=")).map(str::to_string)
    }

    fn keychain(&self, service: &str) -> Result<Option<String>, String> {
        if !is_valid_keychain_service(service) {
            return Ok(None);
        }
        crate::factory::broker::keychain::find_generic_password(service, KEYCHAIN_TIMEOUT)
    }
}
