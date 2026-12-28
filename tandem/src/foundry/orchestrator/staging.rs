//! Runs the configured staging smoke test for a pull request and records the result.
//!
//! The command is an argv, never a shell line, with no stdin, a hard timeout and an
//! output cap. Its output goes to a redacted, owner-only log. The result decides
//! the `staging_status` the merge gate and the cleanup gate read.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::factory::argv::{has_control_chars, wraps_a_shell};
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError, guard_symlink, private_dir, private_file};
use crate::prs::runner::{MAX_OUTPUT_BYTES, RunError, command_runner};

pub const MAX_TIMEOUT_SECS: u64 = 300;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_VERSION_LEN: usize = 64;

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagingConfig {
    pub argv: Vec<String>,
    #[serde(default)]
    pub staging_url: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StagingStatus {
    Ok,
    Failed,
    Timeout,
    NotConfigured,
}

impl StagingStatus {
    /// The value the gates read from `pull_request.staging_status`.
    fn gate_label(self) -> &'static str {
        match self {
            Self::Ok => "PASSED",
            Self::Failed => "FAILED",
            Self::Timeout => "TIMEOUT",
            Self::NotConfigured => "NOT_CONFIGURED",
        }
    }

    fn run_label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Failed => "FAILED",
            Self::Timeout => "TIMEOUT",
            Self::NotConfigured => "NOT_CONFIGURED",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    #[error("invalid staging configuration: {0}")]
    Invalid(&'static str),
    #[error("{0} was not found")]
    NotFound(String),
    #[error("the head commit changed while staging was being verified")]
    HeadMoved,
    #[error("storage: {0}")]
    Storage(String),
}

fn storage(error: FoundryDbError) -> StagingError {
    StagingError::Storage(error.to_string())
}

fn is_local_host(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1"
}

pub(crate) fn valid_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => match url.strip_prefix("http://") {
            Some(rest) => (false, rest),
            None => return false,
        },
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains('@')
        && !host.is_empty()
        && (secure || is_local_host(host))
}

pub fn validate_config(config: &StagingConfig) -> Result<(), StagingError> {
    if config.argv.first().is_none_or(|program| program.is_empty()) {
        return Err(StagingError::Invalid("the command is empty"));
    }
    if has_control_chars(&config.argv) {
        return Err(StagingError::Invalid("the command has control characters"));
    }
    if wraps_a_shell(&config.argv) {
        return Err(StagingError::Invalid("shell wrappers are not allowed"));
    }
    if !(1..=MAX_TIMEOUT_SECS).contains(&config.timeout_secs) {
        return Err(StagingError::Invalid(
            "the timeout must be 1 to 300 seconds",
        ));
    }
    if config
        .staging_url
        .as_deref()
        .is_some_and(|url| !valid_url(url))
    {
        return Err(StagingError::Invalid(
            "the staging URL must be https, or http on localhost",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingTarget {
    pub pr_id: String,
    pub sprint_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingOutcome {
    pub status: StagingStatus,
    pub version: Option<String>,
}

/// `version: 1.2.3` or `version=1.2.3` on a line of its own.
pub(crate) fn parse_version(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|line| {
        let line = line.trim();
        let (key, value) = line.split_once([':', '='])?;
        let value = value.trim();
        let valid = key.trim().eq_ignore_ascii_case("version")
            && !value.is_empty()
            && value.len() <= MAX_VERSION_LEN
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
        valid.then(|| value.to_string())
    })
}

pub struct StagingVerifier<D: FoundryDb> {
    repo: Repo<D>,
    factory_dir: PathBuf,
    cwd: PathBuf,
}

impl<D: FoundryDb> StagingVerifier<D> {
    pub fn new(repo: Repo<D>, factory_dir: PathBuf, cwd: PathBuf) -> Self {
        Self {
            repo,
            factory_dir,
            cwd,
        }
    }

    fn write_log(&self, id: &str, text: &str) -> Result<PathBuf, StagingError> {
        let dir = self.factory_dir.join("logs");
        private_dir(&dir).map_err(storage)?;
        let path = dir.join(format!("{id}.log"));
        guard_symlink(&path).map_err(storage)?;
        let clean = redact(text, &RedactContext::new()).into_string();
        std::fs::write(&path, clean).map_err(|e| StagingError::Storage(e.to_string()))?;
        private_file(&path).map_err(storage)?;
        Ok(path)
    }

    /// Stores the verdict only while the request is still at the commit it was
    /// reached for.
    async fn set_gate(
        &self,
        pr_id: &str,
        head_sha: &str,
        status: StagingStatus,
    ) -> Result<(), StagingError> {
        let stored = self
            .repo
            .update::<PullRequestRecord>(pr_id, |p| {
                if p.head_sha == head_sha {
                    p.staging_status = status.gate_label().to_string();
                }
            })
            .await
            .map_err(storage)?;
        if stored.is_none_or(|p| p.head_sha != head_sha) {
            return Err(StagingError::HeadMoved);
        }
        Ok(())
    }

    /// Runs the smoke test from the `[staging]` table of `.factory/config.toml`.
    pub async fn verify_configured(
        &self,
        config: &crate::foundry::config::FactoryConfig,
        target: &StagingTarget,
    ) -> Result<StagingOutcome, StagingError> {
        self.verify(config.staging_config().as_ref(), target).await
    }

    /// Runs the smoke test, if one is configured, and stores the result on the pull
    /// request, the sprint and a `worker_run`. Without a configuration nothing runs
    /// and the gate reads `NOT_CONFIGURED`.
    pub async fn verify(
        &self,
        config: Option<&StagingConfig>,
        target: &StagingTarget,
    ) -> Result<StagingOutcome, StagingError> {
        let pull = self
            .repo
            .get::<PullRequestRecord>(&target.pr_id)
            .await
            .map_err(storage)?
            .ok_or_else(|| StagingError::NotFound(target.pr_id.clone()))?;
        let system = Actor {
            kind: ActorKind::System,
            id: "staging".to_string(),
        };

        let Some(config) = config else {
            self.set_gate(&pull.id, &pull.head_sha, StagingStatus::NotConfigured)
                .await?;
            self.repo
                .audit(
                    system,
                    "staging.not_configured",
                    &pull.id,
                    json!({"head_sha": pull.head_sha}),
                )
                .await
                .map_err(storage)?;
            return Ok(StagingOutcome {
                status: StagingStatus::NotConfigured,
                version: None,
            });
        };
        validate_config(config)?;

        let cwd = self.cwd.clone();
        let argv = config.argv.clone();
        let timeout = Duration::from_secs(config.timeout_secs);
        let result = tokio::task::spawn_blocking(move || {
            let run = command_runner(PathBuf::from(&argv[0]), timeout, MAX_OUTPUT_BYTES);
            run(Path::new(&cwd), &argv[1..])
        })
        .await
        .map_err(|e| StagingError::Storage(e.to_string()))?;

        let (status, text, version) = match result {
            Ok(run) => {
                let status = if run.code == 0 {
                    StagingStatus::Ok
                } else {
                    StagingStatus::Failed
                };
                let version = (status == StagingStatus::Ok)
                    .then(|| parse_version(&run.stdout))
                    .flatten();
                (status, format!("{}\n{}", run.stdout, run.stderr), version)
            }
            Err(RunError::Timeout) => (StagingStatus::Timeout, String::new(), None),
            Err(_) => (StagingStatus::Failed, String::new(), None),
        };

        let run_id = format!("staging-{}", uuid::Uuid::new_v4().simple());
        let log = self.write_log(&run_id, &text)?;
        let sprint = match &target.sprint_id {
            Some(id) => self
                .repo
                .get::<SprintRecord>(id)
                .await
                .map_err(storage)?
                .map(|s| s.id),
            None => None,
        };
        self.repo
            .put(WorkerRunRecord {
                id: run_id,
                task: pull.task.clone().unwrap_or_else(|| pull.id.clone()),
                sprint: sprint.clone(),
                runner_type: RunnerType::LocalWorktree,
                external_run_id: version.clone(),
                status: status.run_label().to_string(),
                tokens_used: 0,
                cost_usd: 0.0,
                log_path: Some(log.display().to_string()),
                failure_kind: None,
                route: None,
                cost_source: None,
            })
            .await
            .map_err(storage)?;
        self.set_gate(&pull.id, &pull.head_sha, status).await?;
        if let (StagingStatus::Ok, Some(id), Some(url)) = (status, &sprint, &config.staging_url) {
            self.repo
                .update::<SprintRecord>(id, |s| s.staging_url = Some(url.clone()))
                .await
                .map_err(storage)?;
        }
        self.repo
            .audit(
                system,
                "staging.verified",
                &pull.id,
                json!({"status": status, "version": version, "head_sha": pull.head_sha}),
            )
            .await
            .map_err(storage)?;
        Ok(StagingOutcome { status, version })
    }
}
