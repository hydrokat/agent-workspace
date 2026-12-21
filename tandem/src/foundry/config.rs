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
use super::store::models::FactoryState;
use super::store::{guard_symlink, private_dir, private_file};
use crate::factory::argv::{has_control_chars, wraps_a_shell};

pub const CONFIG_FILE: &str = "config.toml";
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

const TEMPLATE: &str = include_str!("../../../templates/foundry/config.toml");

const MAX_WORKERS: (i64, i64) = (1, 16);
const TOKEN_BUDGET: (i64, i64) = (1, 1_000_000_000);
const CYCLE_CAP: (i64, i64) = (1, 10);
const STAGING_TIMEOUT: (i64, i64) = (1, MAX_TIMEOUT_SECS as i64);
const DEFAULT_STAGING_TIMEOUT: u64 = 120;
const MAX_TEXT_LEN: usize = 200;

const KEYS: [&str; 8] = [
    "max_workers",
    "token_budget",
    "review_cycle_cap",
    "ci_fix_cap",
    "forge",
    "base_branch",
    "checks_file",
    "staging",
];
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FactoryConfig {
    pub max_workers: u32,
    pub token_budget: u64,
    pub review_cycle_cap: u32,
    pub ci_fix_cap: u32,
    pub forge: Forge,
    pub base_branch: Option<String>,
    pub checks_file: Option<String>,
    pub staging: Option<StagingSettings>,
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self {
            max_workers: 5,
            token_budget: 500_000,
            review_cycle_cap: 3,
            ci_fix_cap: 3,
            forge: Forge::Auto,
            base_branch: None,
            checks_file: None,
            staging: None,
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
        let small = |key, default: u32, range| -> Result<u32, ConfigError> {
            Ok(number(&table, key, range)?.map_or(default, |v| v as u32))
        };
        Ok(Self {
            max_workers: small("max_workers", defaults.max_workers, MAX_WORKERS)?,
            token_budget: number(&table, "token_budget", TOKEN_BUDGET)?
                .map_or(defaults.token_budget, |v| v as u64),
            review_cycle_cap: small("review_cycle_cap", defaults.review_cycle_cap, CYCLE_CAP)?,
            ci_fix_cap: small("ci_fix_cap", defaults.ci_fix_cap, CYCLE_CAP)?,
            forge: forge(&table)?,
            base_branch,
            checks_file,
            staging,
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

/// Writes the default file beside the target and links it into place, so a file
/// that appears meanwhile is never overwritten and a reader never sees half a file.
fn write_default(factory_dir: &Path, seed: &Seed) -> Result<(), ConfigError> {
    let io = |e: std::io::Error| ConfigError::Io(e.to_string());
    private_dir(factory_dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    let staged = factory_dir.join(format!(".{CONFIG_FILE}.{}.tmp", std::process::id()));
    guard_symlink(&staged).map_err(|_| ConfigError::Symlink)?;
    let _ = std::fs::remove_file(&staged);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options.open(&staged).and_then(|mut file| {
        file.write_all(FactoryConfig::default_file(seed).as_bytes())?;
        file.sync_all()
    });
    let linked = written
        .map_err(io)
        .and_then(|()| private_file(&staged).map_err(|e| ConfigError::Io(e.to_string())))
        .and_then(
            |()| match std::fs::hard_link(&staged, factory_dir.join(CONFIG_FILE)) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(io(e)),
                _ => Ok(()),
            },
        );
    let _ = std::fs::remove_file(&staged);
    linked
}
