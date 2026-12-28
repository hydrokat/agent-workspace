//! Foundry settings read from `.factory/config.toml`.
//!
//! The file is written with commented defaults on first start and read on every
//! start after that. Only known keys are accepted, every number has a range, and
//! no key can hold a credential.

use std::io::Write;
use std::path::Path;

use serde::Serialize;
use toml::{Table, Value};

use super::orchestrator::staging::{MAX_TIMEOUT_SECS, StagingConfig, valid_url};
use super::runner::agy::AgyPermissions;
use super::runner::env::SignIn;
use super::runner::prices::PriceEntry;
use super::store::models::{FactoryState, SlotRole};
use super::store::{guard_symlink, private_dir, private_file};
use crate::factory::argv::{has_control_chars, wraps_a_shell};

pub const CONFIG_FILE: &str = "config.toml";
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

const TEMPLATE: &str = include_str!("../../../templates/foundry/config.toml");

const MAX_WORKERS: (i64, i64) = (1, 16);
const TOKEN_BUDGET: (i64, i64) = (1, 1_000_000_000);
const CYCLE_CAP: (i64, i64) = (1, 10);
const CI_POLL_SECS: (i64, i64) = (15, 600);
const STAGING_TIMEOUT: (i64, i64) = (1, MAX_TIMEOUT_SECS as i64);
const DEFAULT_STAGING_TIMEOUT: u64 = 120;
const MAX_TEXT_LEN: usize = 200;

/// The models a role can be set to.
pub const MODELS: [&str; 11] = [
    "claude-fable-5-2",
    "claude-opus-5-6",
    "claude-opus-5-5",
    "claude-opus-4-7",
    "claude-sonnet-5-6",
    "claude-sonnet-4-6",
    "claude-haiku-5-5",
    "gemini-4-neon",
    "gemini-4-carbon",
    "gemini-4-hydrogen",
    "gemini-helium",
];
/// What a role is set to when it uses the Foundry's own default.
pub const DEFAULT_MODEL_CHOICE: &str = "default";
pub const MODEL_ROLES: [&str; 5] = ["planner", "coder", "reviewer", "integrator", "hotfixer"];
pub const ORCHESTRATOR_CLIS: [&str; 3] = ["agy", "claude", "opencode"];
pub const FOUNDRY_THEME_NAMES: [&str; 4] = ["foundry", "phosphor", "ice", "crimson"];
const NUMBERS: [&str; 4] = [
    "max_workers",
    "token_budget",
    "review_cycle_cap",
    "ci_fix_cap",
];
const TOGGLES: [&str; 6] = [
    "show_bubbles",
    "show_trails",
    "show_packets",
    "auto_assign",
    "gemini_sdk_enabled",
    "agy_enabled",
];

const KEYS: [&str; 22] = [
    "sign_in",
    "agy_permissions",
    "auto_merge",
    "gemini_sdk_enabled",
    "agy_enabled",
    "models",
    "orchestrator",
    "theme",
    "show_bubbles",
    "show_trails",
    "show_packets",
    "auto_assign",
    "max_workers",
    "token_budget",
    "review_cycle_cap",
    "ci_fix_cap",
    "forge",
    "base_branch",
    "checks_file",
    "ci_poll_secs",
    "staging",
    "gemini_prices",
];
const ORCHESTRATOR_KEYS: [&str; 2] = ["cli", "model"];
const STAGING_KEYS: [&str; 4] = [
    "deploy_workflow",
    "health_url",
    "probe_argv",
    "timeout_secs",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Forge {
    Auto,
    Github,
    Gitlab,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StagingSettings {
    pub deploy_workflow: Option<String>,
    pub health_url: Option<String>,
    pub probe_argv: Option<Vec<String>>,
    pub timeout_secs: u64,
}

/// The model each role runs on; `None` is the Foundry's default for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RoleModels {
    pub planner: Option<String>,
    pub coder: Option<String>,
    pub reviewer: Option<String>,
    pub integrator: Option<String>,
    pub hotfixer: Option<String>,
}

impl RoleModels {
    pub fn for_role(&self, role: SlotRole) -> Option<&str> {
        match role {
            SlotRole::Planner => &self.planner,
            SlotRole::Coder => &self.coder,
            SlotRole::Reviewer => &self.reviewer,
            SlotRole::Integrator => &self.integrator,
            SlotRole::Hotfixer => &self.hotfixer,
        }
        .as_deref()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OrchestratorConfig {
    pub cli: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FactoryConfig {
    pub sign_in: SignIn,
    /// What `agy` may do without asking. More than `sandboxed` also needs the user's
    /// confirmation.
    pub agy_permissions: AgyPermissions,
    /// Whether requests that passed everything are merged without asking. It also needs
    /// the user's confirmation.
    pub auto_merge: bool,
    pub gemini_sdk_enabled: bool,
    pub agy_enabled: bool,
    pub models: RoleModels,
    pub orchestrator: OrchestratorConfig,
    pub theme: String,
    pub show_bubbles: bool,
    pub show_trails: bool,
    pub show_packets: bool,
    pub auto_assign: bool,
    pub max_workers: u32,
    pub token_budget: u64,
    pub review_cycle_cap: u32,
    pub ci_fix_cap: u32,
    pub forge: Forge,
    pub base_branch: Option<String>,
    pub checks_file: Option<String>,
    /// How often the dashboard asks the forge about open requests.
    pub ci_poll_secs: u64,
    pub staging: Option<StagingSettings>,
    pub gemini_prices: Vec<PriceEntry>,
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self {
            sign_in: SignIn::ApiKey,
            agy_permissions: AgyPermissions::Sandboxed,
            auto_merge: false,
            gemini_sdk_enabled: false,
            agy_enabled: false,
            models: RoleModels::default(),
            orchestrator: OrchestratorConfig::default(),
            theme: "foundry".to_string(),
            show_bubbles: true,
            show_trails: true,
            show_packets: true,
            auto_assign: true,
            max_workers: 5,
            token_budget: 500_000,
            review_cycle_cap: 3,
            ci_fix_cap: 3,
            forge: Forge::Auto,
            base_branch: None,
            checks_file: None,
            ci_poll_secs: 30,
            staging: None,
            gemini_prices: Vec::new(),
        }
    }
}

/// Values carried over from an existing workspace into its first config file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seed {
    pub max_workers: Option<u32>,
    pub token_budget: Option<u64>,
}

impl Seed {
    pub fn from_state(state: &FactoryState) -> Self {
        Self {
            max_workers: Some(state.max_workers),
            token_budget: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("unknown key `{0}` in .factory/config.toml")]
    UnknownKey(String),
    #[error("`{0}` cannot be changed here; edit .factory/config.toml")]
    Fixed(String),
    #[error("that looks like a key; keys stay in your environment, such as ANTHROPIC_API_KEY")]
    KeyShaped,
    #[error("`{key}` must be {min} to {max} (got {value})")]
    OutOfRange {
        key: &'static str,
        min: i64,
        max: i64,
        value: i64,
    },
    #[error("`{key}` {reason}")]
    Invalid { key: &'static str, reason: String },
    #[error(".factory/config.toml must not be a symlink")]
    Symlink,
    #[error(".factory/config.toml must be at most 64 KiB")]
    TooLarge,
    #[error(".factory/config.toml must be a regular file")]
    NotAFile,
    #[error(".factory/config.toml is not valid TOML: {0}")]
    Parse(String),
    #[error(".factory/config.toml: {0}")]
    Io(String),
}

fn invalid(key: &'static str, reason: &str) -> ConfigError {
    ConfigError::Invalid {
        key,
        reason: reason.to_string(),
    }
}

/// The name a key has inside its own table: `staging.timeout_secs` is `timeout_secs`.
fn local(key: &str) -> &str {
    key.rsplit('.').next().unwrap_or(key)
}

fn number(table: &Table, key: &'static str, range: (i64, i64)) -> Result<Option<i64>, ConfigError> {
    let Some(value) = table.get(local(key)) else {
        return Ok(None);
    };
    let Value::Integer(value) = value else {
        return Err(invalid(key, "must be a whole number"));
    };
    if !(range.0..=range.1).contains(value) {
        return Err(ConfigError::OutOfRange {
            key,
            min: range.0,
            max: range.1,
            value: *value,
        });
    }
    Ok(Some(*value))
}

fn text(table: &Table, key: &'static str) -> Result<Option<String>, ConfigError> {
    match table.get(local(key)) {
        None => Ok(None),
        Some(Value::String(value)) => {
            if value.is_empty() || value.len() > MAX_TEXT_LEN || value.chars().any(char::is_control)
            {
                return Err(invalid(
                    key,
                    "must be 1 to 200 characters with no control characters",
                ));
            }
            Ok(Some(value.clone()))
        }
        Some(_) => Err(invalid(key, "must be a string")),
    }
}

fn refuse_unknown(table: &Table, known: &[&str], prefix: &str) -> Result<(), ConfigError> {
    match table.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(ConfigError::UnknownKey(format!("{prefix}{key}"))),
        None => Ok(()),
    }
}

fn valid_branch(name: &str) -> bool {
    !name.starts_with(['-', '/'])
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with(".lock")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
}

fn valid_relative_path(path: &str) -> bool {
    !path.starts_with(['/', '\\'])
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn valid_workflow(name: &str) -> bool {
    (name.ends_with(".yml") || name.ends_with(".yaml"))
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn probe_argv(table: &Table) -> Result<Option<Vec<String>>, ConfigError> {
    const KEY: &str = "staging.probe_argv";
    let Some(value) = table.get(local(KEY)) else {
        return Ok(None);
    };
    let argv: Option<Vec<String>> = value
        .as_array()
        .and_then(|items| items.iter().map(|i| i.as_str().map(String::from)).collect());
    let argv = argv.ok_or_else(|| invalid(KEY, "must be a list of strings"))?;
    if argv.first().is_none_or(String::is_empty) {
        return Err(invalid(KEY, "must name a program"));
    }
    if has_control_chars(&argv) {
        return Err(invalid(KEY, "must not hold control characters"));
    }
    if wraps_a_shell(&argv) {
        return Err(invalid(
            KEY,
            "must be an argument list, not a shell command line",
        ));
    }
    Ok(Some(argv))
}

fn gemini_prices(table: &Table) -> Result<Vec<PriceEntry>, ConfigError> {
    let Some(value) = table.get("gemini_prices") else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(invalid("gemini_prices", "must be a list of tables"));
    };
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let entry: PriceEntry = item
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| invalid("gemini_prices", e.message()))?;
        entry
            .validate()
            .map_err(|reason| invalid("gemini_prices", &reason))?;
        entries.push(entry);
    }
    Ok(entries)
}

fn staging(table: &Table) -> Result<StagingSettings, ConfigError> {
    refuse_unknown(table, &STAGING_KEYS, "staging.")?;
    let deploy_workflow = text(table, "staging.deploy_workflow")?;
    if deploy_workflow
        .as_deref()
        .is_some_and(|name| !valid_workflow(name))
    {
        return Err(invalid(
            "staging.deploy_workflow",
            "must be a workflow file name ending in .yml or .yaml, with no folder",
        ));
    }
    let health_url = text(table, "staging.health_url")?;
    if health_url.as_deref().is_some_and(|url| !valid_url(url)) {
        return Err(invalid(
            "staging.health_url",
            "must be https, or http on localhost, with no user or password",
        ));
    }
    let probe_argv = probe_argv(table)?;
    if health_url.is_none() && probe_argv.is_none() {
        return Err(invalid("staging", "needs health_url or probe_argv"));
    }
    let timeout_secs = number(table, "staging.timeout_secs", STAGING_TIMEOUT)?
        .map_or(DEFAULT_STAGING_TIMEOUT, |v| v as u64);
    Ok(StagingSettings {
        deploy_workflow,
        health_url,
        probe_argv,
        timeout_secs,
    })
}

fn sign_in(table: &Table) -> Result<SignIn, ConfigError> {
    let wrong = || {
        invalid(
            "sign_in",
            "must be \"api_key\", \"bedrock\", \"vertex\" or \"subscription\"",
        )
    };
    match table.get("sign_in") {
        None => Ok(SignIn::ApiKey),
        Some(Value::String(name)) => SignIn::from_name(name).ok_or_else(wrong),
        Some(_) => Err(wrong()),
    }
}

fn agy_permissions(table: &Table) -> Result<AgyPermissions, ConfigError> {
    let wrong = || {
        invalid(
            "agy_permissions",
            "must be \"sandboxed\", \"auto\" or \"skip\"",
        )
    };
    match table.get("agy_permissions") {
        None => Ok(AgyPermissions::default()),
        Some(Value::String(name)) => AgyPermissions::from_name(name).ok_or_else(wrong),
        Some(_) => Err(wrong()),
    }
}

fn models(table: &Table) -> Result<RoleModels, ConfigError> {
    let inner = match table.get("models") {
        None => return Ok(RoleModels::default()),
        Some(Value::Table(inner)) => inner,
        Some(_) => return Err(invalid("models", "must be a table")),
    };
    refuse_unknown(inner, &MODEL_ROLES, "models.")?;
    let model = |key| -> Result<Option<String>, ConfigError> {
        let value = text(inner, key)?;
        if value.as_deref().is_some_and(|m| !MODELS.contains(&m)) {
            return Err(invalid(key, "is not a model the Foundry knows"));
        }
        Ok(value)
    };
    Ok(RoleModels {
        planner: model("models.planner")?,
        coder: model("models.coder")?,
        reviewer: model("models.reviewer")?,
        integrator: model("models.integrator")?,
        hotfixer: model("models.hotfixer")?,
    })
}

fn orchestrator(table: &Table) -> Result<OrchestratorConfig, ConfigError> {
    let inner = match table.get("orchestrator") {
        None => return Ok(OrchestratorConfig::default()),
        Some(Value::Table(inner)) => inner,
        Some(_) => return Err(invalid("orchestrator", "must be a table")),
    };
    refuse_unknown(inner, &ORCHESTRATOR_KEYS, "orchestrator.")?;
    let cli = text(inner, "orchestrator.cli")?;
    if cli
        .as_deref()
        .is_some_and(|c| !ORCHESTRATOR_CLIS.contains(&c))
    {
        return Err(invalid(
            "orchestrator.cli",
            "must be \"agy\", \"claude\" or \"opencode\"",
        ));
    }
    let model = text(inner, "orchestrator.model")?;
    Ok(OrchestratorConfig { cli, model })
}

fn theme(table: &Table) -> Result<String, ConfigError> {
    let wrong = || {
        invalid(
            "theme",
            "must be \"foundry\", \"phosphor\", \"ice\" or \"crimson\"",
        )
    };
    match table.get("theme") {
        None => Ok("foundry".to_string()),
        Some(Value::String(name)) if FOUNDRY_THEME_NAMES.contains(&name.as_str()) => {
            Ok(name.clone())
        }
        Some(_) => Err(wrong()),
    }
}

fn toggle(table: &Table, key: &'static str, default: bool) -> Result<bool, ConfigError> {
    match table.get(local(key)) {
        None => Ok(default),
        Some(Value::Boolean(on)) => Ok(*on),
        Some(_) => Err(invalid(key, "must be true or false")),
    }
}

/// `source` with `name` in `table` (the top level when `None`) set to `value`,
/// or removed, leaving every other line as it was.
fn edited(source: &str, table: Option<&str>, name: &str, value: Option<&str>) -> String {
    let mut lines: Vec<String> = source.lines().map(String::from).collect();
    let header = |line: &str| line.trim_start().starts_with('[');
    let start = match table {
        None => Some(0),
        Some(table) => lines
            .iter()
            .position(|l| l.trim() == format!("[{table}]"))
            .map(|i| i + 1),
    };
    let line = value.map(|value| format!("{name} = {value}"));
    let Some(start) = start else {
        if let (Some(table), Some(line)) = (table, line) {
            lines.extend([String::new(), format!("[{table}]"), line]);
        }
        return lines.join("\n") + "\n";
    };
    let end = lines[start..]
        .iter()
        .position(|l| header(l))
        .map_or(lines.len(), |i| start + i);
    let found = lines[start..end].iter().position(|l| {
        l.trim_start()
            .strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    });
    match (found, line) {
        (Some(i), Some(line)) => lines[start + i] = line,
        (Some(i), None) => {
            lines.remove(start + i);
        }
        (None, Some(line)) => {
            // After the last setting, so uncommenting an example below it
            // cannot take the new key into its table.
            let after = lines[start..end]
                .iter()
                .rposition(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
                .map_or(start, |i| start + i + 1);
            lines.insert(after, line);
        }
        (None, None) => {}
    }
    lines.join("\n") + "\n"
}

fn key_shaped(value: &str) -> bool {
    value.starts_with("AQ.")
        || ["sk-", "AKIA", "ghp_", "AIza"]
            .iter()
            .any(|prefix| value.contains(prefix))
}

fn forge(table: &Table) -> Result<Forge, ConfigError> {
    let wrong = || invalid("forge", "must be \"auto\", \"github\" or \"gitlab\"");
    match table.get("forge") {
        None => Ok(Forge::Auto),
        Some(Value::String(value)) => match value.as_str() {
            "auto" => Ok(Forge::Auto),
            "github" => Ok(Forge::Github),
            "gitlab" => Ok(Forge::Gitlab),
            _ => Err(wrong()),
        },
        Some(_) => Err(wrong()),
    }
}

fn within(value: Option<u64>, range: (i64, i64)) -> Option<u64> {
    value.filter(|v| i64::try_from(*v).is_ok_and(|v| (range.0..=range.1).contains(&v)))
}

impl FactoryConfig {
    pub fn parse(source: &str) -> Result<Self, ConfigError> {
        let table: Table = source
            .parse()
            .map_err(|e: toml::de::Error| ConfigError::Parse(e.message().to_string()))?;
        refuse_unknown(&table, &KEYS, "")?;
        let defaults = Self::default();
        let base_branch = text(&table, "base_branch")?;
        if base_branch
            .as_deref()
            .is_some_and(|name| !valid_branch(name))
        {
            return Err(invalid("base_branch", "must be a plain branch name"));
        }
        let checks_file = text(&table, "checks_file")?;
        if checks_file
            .as_deref()
            .is_some_and(|path| !valid_relative_path(path))
        {
            return Err(invalid(
                "checks_file",
                "must be a path inside the repository, with no `..`",
            ));
        }
        let staging = match table.get("staging") {
            None => None,
            Some(Value::Table(inner)) => Some(staging(inner)?),
            Some(_) => return Err(invalid("staging", "must be a table")),
        };
        let gemini_prices = gemini_prices(&table)?;
        let small = |key, default: u32, range| -> Result<u32, ConfigError> {
            Ok(number(&table, key, range)?.map_or(default, |v| v as u32))
        };
        Ok(Self {
            sign_in: sign_in(&table)?,
            agy_permissions: agy_permissions(&table)?,
            auto_merge: match table.get("auto_merge") {
                None => defaults.auto_merge,
                Some(Value::Boolean(on)) => *on,
                Some(_) => return Err(invalid("auto_merge", "must be true or false")),
            },
            gemini_sdk_enabled: toggle(&table, "gemini_sdk_enabled", defaults.gemini_sdk_enabled)?,
            agy_enabled: toggle(&table, "agy_enabled", defaults.agy_enabled)?,
            models: models(&table)?,
            orchestrator: orchestrator(&table)?,
            theme: theme(&table)?,
            show_bubbles: toggle(&table, "show_bubbles", defaults.show_bubbles)?,
            show_trails: toggle(&table, "show_trails", defaults.show_trails)?,
            show_packets: toggle(&table, "show_packets", defaults.show_packets)?,
            auto_assign: toggle(&table, "auto_assign", defaults.auto_assign)?,
            max_workers: small("max_workers", defaults.max_workers, MAX_WORKERS)?,
            token_budget: number(&table, "token_budget", TOKEN_BUDGET)?
                .map_or(defaults.token_budget, |v| v as u64),
            review_cycle_cap: small("review_cycle_cap", defaults.review_cycle_cap, CYCLE_CAP)?,
            ci_fix_cap: small("ci_fix_cap", defaults.ci_fix_cap, CYCLE_CAP)?,
            forge: forge(&table)?,
            base_branch,
            checks_file,
            ci_poll_secs: number(&table, "ci_poll_secs", CI_POLL_SECS)?
                .map_or(defaults.ci_poll_secs, |v| v as u64),
            staging,
            gemini_prices,
        })
    }

    /// The commented default file, with in-range seed values in place of the defaults.
    pub fn default_file(seed: &Seed) -> String {
        let defaults = Self::default();
        let max_workers = within(seed.max_workers.map(u64::from), MAX_WORKERS)
            .unwrap_or(u64::from(defaults.max_workers));
        let token_budget = within(seed.token_budget, TOKEN_BUDGET).unwrap_or(defaults.token_budget);
        TEMPLATE
            .replace("{max_workers}", &max_workers.to_string())
            .replace("{token_budget}", &token_budget.to_string())
    }

    /// Reads `<factory_dir>/config.toml`, first writing the commented defaults
    /// (owner-only) when the file does not exist.
    pub fn load(factory_dir: &Path, seed: &Seed) -> Result<Self, ConfigError> {
        let path = factory_dir.join(CONFIG_FILE);
        let io = |e: std::io::Error| ConfigError::Io(e.to_string());
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                write_default(factory_dir, seed)?;
                std::fs::symlink_metadata(&path).map_err(io)?
            }
            Err(e) => return Err(io(e)),
        };
        if metadata.file_type().is_symlink() {
            return Err(ConfigError::Symlink);
        }
        if !metadata.is_file() {
            return Err(ConfigError::NotAFile);
        }
        if metadata.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        Self::parse(&read_capped(&path, &metadata)?)
    }

    /// Changes one setting in `<factory_dir>/config.toml`. The whole file is
    /// checked before it replaces the old one.
    pub fn set(factory_dir: &Path, key: &str, value: &str) -> Result<Self, ConfigError> {
        if key_shaped(value) {
            return Err(ConfigError::KeyShaped);
        }
        let quoted = || Value::String(value.to_string()).to_string();
        let (table, name, rendered) = if let Some(role) = key.strip_prefix("models.") {
            if !MODEL_ROLES.contains(&role) {
                return Err(ConfigError::UnknownKey(key.to_string()));
            }
            let rendered = (value != DEFAULT_MODEL_CHOICE).then(quoted);
            (Some("models"), role, rendered)
        } else if let Some(field) = key.strip_prefix("orchestrator.") {
            if !ORCHESTRATOR_KEYS.contains(&field) {
                return Err(ConfigError::UnknownKey(key.to_string()));
            }
            let rendered = (value != DEFAULT_MODEL_CHOICE).then(quoted);
            (Some("orchestrator"), field, rendered)
        } else if ["sign_in", "agy_permissions", "theme"].contains(&key) {
            (None, key, Some(quoted()))
        } else if key == "auto_merge" || TOGGLES.contains(&key) {
            let on = match value {
                "on" | "true" => true,
                "off" | "false" => false,
                _ => {
                    return Err(invalid(
                        if key == "auto_merge" {
                            "auto_merge"
                        } else if key == "show_bubbles" {
                            "show_bubbles"
                        } else if key == "show_trails" {
                            "show_trails"
                        } else if key == "show_packets" {
                            "show_packets"
                        } else if key == "gemini_sdk_enabled" {
                            "gemini_sdk_enabled"
                        } else if key == "agy_enabled" {
                            "agy_enabled"
                        } else {
                            "auto_assign"
                        },
                        "must be on or off",
                    ));
                }
            };
            (None, key, Some(on.to_string()))
        } else if let Some(number) = NUMBERS.iter().find(|n| **n == key) {
            let parsed: i64 = value
                .parse()
                .map_err(|_| invalid(number, "must be a whole number"))?;
            (None, key, Some(parsed.to_string()))
        } else {
            return Err(ConfigError::Fixed(key.to_string()));
        };
        // Actions run concurrently, and each change rewrites the whole file.
        static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _changing = CHANGING.lock().unwrap_or_else(|held| held.into_inner());
        Self::load(factory_dir, &Seed::default())?;
        let io = |e: std::io::Error| ConfigError::Io(e.to_string());
        let path = factory_dir.join(CONFIG_FILE);
        let source = std::fs::read_to_string(&path).map_err(io)?;
        let text = edited(&source, table, name, rendered.as_deref());
        if text.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let config = Self::parse(&text)?;
        let staged = staged(factory_dir)?;
        let written = create_private(&staged, &text)
            .and_then(|()| std::fs::rename(&staged, &path).map_err(io));
        if written.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        written.map(|()| config)
    }

    /// The smoke test the staging verifier runs, when a probe command is set.
    pub fn staging_config(&self) -> Option<StagingConfig> {
        let staging = self.staging.as_ref()?;
        Some(StagingConfig {
            argv: staging.probe_argv.clone()?,
            staging_url: staging.health_url.clone(),
            timeout_secs: staging.timeout_secs,
        })
    }
}

/// Reads the file that was checked, refusing one swapped in after the checks,
/// and never more than the size cap, even if it grows meanwhile.
fn read_capped(path: &Path, checked: &std::fs::Metadata) -> Result<String, ConfigError> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| ConfigError::Io(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file
            .metadata()
            .map_err(|e| ConfigError::Io(e.to_string()))?;
        if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
            return Err(ConfigError::Symlink);
        }
    }
    #[cfg(not(unix))]
    let _ = checked;
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ConfigError::Io(e.to_string()))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| ConfigError::Parse("the file is not UTF-8".into()))
}

/// A clear path beside the config file to write its replacement at.
fn staged(factory_dir: &Path) -> Result<std::path::PathBuf, ConfigError> {
    let staged = factory_dir.join(format!(".{CONFIG_FILE}.{}.tmp", std::process::id()));
    guard_symlink(&staged).map_err(|_| ConfigError::Symlink)?;
    let _ = std::fs::remove_file(&staged);
    Ok(staged)
}

/// Writes a new owner-only file and syncs it.
fn create_private(path: &Path, text: &str) -> Result<(), ConfigError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .map_err(|e| ConfigError::Io(e.to_string()))?;
    private_file(path).map_err(|e| ConfigError::Io(e.to_string()))
}

/// Writes the default file beside the target and links it into place, so a file
/// that appears meanwhile is never overwritten and a reader never sees half a file.
fn write_default(factory_dir: &Path, seed: &Seed) -> Result<(), ConfigError> {
    let io = |e: std::io::Error| ConfigError::Io(e.to_string());
    private_dir(factory_dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    let staged = staged(factory_dir)?;
    let written = create_private(&staged, &FactoryConfig::default_file(seed));
    let linked =
        written.and_then(
            |()| match std::fs::hard_link(&staged, factory_dir.join(CONFIG_FILE)) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(io(e)),
                _ => Ok(()),
            },
        );
    let _ = std::fs::remove_file(&staged);
    linked
}
