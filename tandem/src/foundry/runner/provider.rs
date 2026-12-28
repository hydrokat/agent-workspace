//! Picks what a run is started with: Claude, or for a Gemini model the Antigravity SDK
//! or the user's own `agy` login.
//!
//! The choice is made before each run and recorded with it. `agy` is asked only
//! whether it is signed in: its exit code is read, never its output or its files.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::process::{Child, Command};

use crate::antigravity_setup::Installer;
use crate::foundry::config::{FactoryConfig, RoleModels, Seed};
use crate::foundry::store::models::{Actor, ActorKind, AuditRecord, SlotRole};
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

use super::AgentRunRequest;
use super::antigravity::locate_sdk;
use super::env::login_env;
use super::gemini_key::{GeminiKey, KeySource, KeyStore, system_store};
use super::sidecar::{SidecarCommand, StopTimings, spawn_retrying};

/// The variable that holds the user's Gemini API key.
pub const GEMINI_KEY_VAR: &str = "GEMINI_API_KEY";
/// How the reason of a run that fell back to `agy` starts.
pub const KEY_REJECTED: &str = "the API key was rejected";
/// How the reason of a quota fallback to `agy` starts.
pub const QUOTA_EXHAUSTED: &str = "the API key quota is used up";
/// How long a used-up route stays on cooldown when the API gives no reset time.
pub const QUOTA_COOLDOWN_SECS: u64 = 1800;
/// The audit action for saving or removing the key in `/settings`.
pub const KEY_CHANGED: &str = "settings.antigravity_key";
const STATUS_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Antigravity,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
        }
    }
}

pub fn provider_of(model: &str) -> Provider {
    if model.starts_with("gemini-") {
        Provider::Antigravity
    } else {
        Provider::Claude
    }
}

/// Whether any role is set to a Gemini model.
pub fn uses_antigravity(models: &RoleModels) -> bool {
    [
        SlotRole::Planner,
        SlotRole::Coder,
        SlotRole::Reviewer,
        SlotRole::Integrator,
        SlotRole::Hotfixer,
    ]
    .into_iter()
    .filter_map(|role| models.for_role(role))
    .any(|model| provider_of(model) == Provider::Antigravity)
}

/// Whether `agy` can run on the user's own login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyStatus {
    SignedIn,
    SignedOut,
    /// `agy login --status` did not answer in time.
    TimedOut,
    /// There is no `agy` that may be used, or it did not start.
    Missing,
}

/// How an Antigravity run is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Sdk,
    Agy { reason: String },
    Refused { reasons: Vec<String> },
}

impl Route {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Sdk => "sdk",
            Self::Agy { .. } => "agy",
            Self::Refused { .. } => "refused",
        }
    }

    /// Why this route was taken.
    pub fn reason(&self) -> String {
        match self {
            Self::Sdk => "a Gemini API key is set".to_string(),
            Self::Agy { reason } => reason.clone(),
            Self::Refused { reasons } => reasons.join(", and "),
        }
    }
}

fn key_in(host_env: &[(String, String)]) -> Option<&str> {
    host_env
        .iter()
        .find(|(name, value)| name == GEMINI_KEY_VAR && !value.trim().is_empty())
        .map(|(_, value)| value.trim())
}

pub fn route(host_env: &[(String, String)], agy: AgyStatus) -> Route {
    if key_in(host_env).is_some() {
        return Route::Sdk;
    }
    let no_key = format!("no Gemini API key is set in /settings or {GEMINI_KEY_VAR}");
    let why = match agy {
        AgyStatus::SignedIn => return Route::Agy { reason: no_key },
        AgyStatus::SignedOut => "agy is not signed in",
        AgyStatus::TimedOut => "agy did not say in time whether it is signed in",
        AgyStatus::Missing => "agy is not installed",
    };
    Route::Refused {
        reasons: vec![no_key, why.to_string()],
    }
}

/// The first `name` on `path_var` or in `extra_dirs` that is not part of the workspace, so a
/// repository cannot supply its own.
pub fn find_tool(
    name: &str,
    path_var: &str,
    extra_dirs: &[PathBuf],
    workspace: &Path,
) -> Option<PathBuf> {
    let workspace = workspace.canonicalize().ok()?;
    std::env::split_paths(path_var)
        .chain(extra_dirs.iter().cloned())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .filter(|found| crate::web_deps::is_executable(found))
        .find(|found| {
            found
                .canonicalize()
                .is_ok_and(|real| !real.starts_with(&workspace))
        })
}

pub fn find_agy(path_var: &str, extra_dirs: &[PathBuf], workspace: &Path) -> Option<PathBuf> {
    find_tool("agy", path_var, extra_dirs, workspace)?
        .canonicalize()
        .ok()
}

/// Asks `agy` whether the user is signed in, stopping it and its children at `timeout`.
pub async fn agy_status(
    agy: Option<&Path>,
    host_env: &[(String, String)],
    timeout: Duration,
) -> AgyStatus {
    let Some(agy) = agy else {
        return AgyStatus::Missing;
    };
    let mut command = Command::new(agy);
    command
        .args(["login", "--status"])
        .env_clear()
        .envs(login_env(host_env))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let Ok(child) = spawn_retrying(&mut command).await else {
        return AgyStatus::Missing;
    };
    wait_for_status(child, timeout).await
}

async fn wait_for_status(mut child: Child, timeout: Duration) -> AgyStatus {
    #[cfg(unix)]
    let group = child.id().and_then(|id| i32::try_from(id).ok());
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => AgyStatus::SignedIn,
        Ok(_) => AgyStatus::SignedOut,
        Err(_) => {
            #[cfg(unix)]
            if let Some(group) = group {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(group),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            let _ = child.kill().await;
            AgyStatus::TimedOut
        }
    }
}

/// What an Antigravity run is chosen from.
#[derive(Clone)]
pub struct Antigravity {
    pub host_env: Vec<(String, String)>,
    pub keys: Arc<dyn KeyStore>,
    /// The key in `keys`, once it has been read.
    pub saved_key: Result<Option<GeminiKey>, String>,
    pub agy: Option<PathBuf>,
    pub status_timeout: Duration,
    /// How the SDK sidecar is started, or why it cannot be.
    pub sdk: Result<SidecarCommand, String>,
    /// Installs `sdk` and `agy` before the first run, in a release build.
    pub installer: Option<Arc<Installer>>,
    /// Where the SDK keeps saved sessions, one folder per workspace.
    pub state_dir: PathBuf,
    pub timings: StopTimings,
}

impl fmt::Debug for Antigravity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Antigravity")
            .field("agy", &self.agy)
            .field("sdk", &self.sdk)
            .field("status_timeout", &self.status_timeout)
            .finish_non_exhaustive()
    }
}

impl Antigravity {
    pub fn discover(workspace: &Path) -> Self {
        let host_env: Vec<(String, String)> = std::env::vars().collect();
        let var = |name: &str| {
            host_env
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        let local: Vec<PathBuf> = var("HOME")
            .map(|home| Path::new(&home).join(".local/bin"))
            .into_iter()
            .collect();
        Self {
            agy: find_agy(&var("PATH").unwrap_or_default(), &local, workspace),
            installer: Installer::for_workspace(workspace, &host_env).map(Arc::new),
            host_env,
            keys: system_store(),
            saved_key: Ok(None),
            status_timeout: STATUS_TIMEOUT,
            sdk: locate_sdk().ok_or_else(|| "it is not installed".to_string()),
            state_dir: crate::registry::resolve_state_dir().join("foundry-antigravity"),
            timings: StopTimings::default(),
        }
    }

    /// Waits for what the next run needs to be installed, passing on each step.
    pub async fn ready(&self, see: impl Fn(&str)) -> Self {
        let mut ready = self.with_saved_key().await;
        if let Some(installer) = &self.installer {
            let installed = installer.ensure(ready.key().is_some(), see).await;
            ready.sdk = installed.sdk;
            ready.agy = installed.agy.ok().or(ready.agy);
        }
        ready
    }

    /// The same, with the key read from the keychain and what is installed by now.
    pub async fn with_saved_key(&self) -> Self {
        let keys = self.keys.clone();
        let mut now = self.clone();
        now.saved_key = tokio::task::spawn_blocking(move || keys.read())
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        if let Some(installed) = self.installer.as_ref().and_then(|i| i.installed()) {
            now.sdk = installed.sdk;
            now.agy = installed.agy.ok().or(now.agy);
        }
        now
    }

    /// Installs what Gemini roles need, when a role is set to a Gemini model, without
    /// holding up the caller. Runs of those roles wait for it.
    pub fn install_in_background(&self, factory_dir: &Path) {
        let Some(installer) = self.installer.clone() else {
            return;
        };
        let uses_gemini = FactoryConfig::load(factory_dir, &Seed::default())
            .is_ok_and(|config| uses_antigravity(&config.models));
        if uses_gemini && let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let antigravity = self.clone();
            runtime.spawn(async move {
                let needs_sdk = antigravity.with_saved_key().await.key().is_some();
                installer.ensure(needs_sdk, |_| {}).await
            });
        }
    }

    /// The user's Gemini API key: the one saved in `/settings`, or else the environment's.
    pub fn key(&self) -> Option<&str> {
        match &self.saved_key {
            Ok(Some(key)) => Some(key.expose()),
            _ => key_in(&self.host_env),
        }
    }

    pub fn key_source(&self) -> KeySource {
        match &self.saved_key {
            Ok(Some(_)) => KeySource::Saved,
            _ if self.key().is_some() => KeySource::Environment,
            _ => KeySource::NotSet,
        }
    }

    /// The route for the next run. `agy` is asked only when there is no key.
    pub async fn route(&self) -> Route {
        if self.key().is_some() {
            return Route::Sdk;
        }
        route(&self.host_env, self.agy_status().await)
    }

    pub async fn agy_status(&self) -> AgyStatus {
        agy_status(self.agy.as_deref(), &self.host_env, self.status_timeout).await
    }
}

/// The id of the audit record that holds a run's route.
pub fn route_id(run_id: &str) -> String {
    format!("route:{run_id}")
}

/// Records what a run is about to be started with. The run must not start if this fails.
pub async fn record_route<D: FoundryDb>(
    repo: &Repo<D>,
    req: &AgentRunRequest,
    provider: Provider,
    route: &str,
    reason: &str,
) -> Result<(), FoundryDbError> {
    repo.put(AuditRecord {
        id: route_id(&req.run_id),
        at: repo.now(),
        actor: Actor {
            kind: ActorKind::System,
            id: "foundry".to_string(),
        },
        action: "run.route".to_string(),
        subject: req.run_id.clone(),
        details: json!({
            "provider": provider.name(),
            "route": route,
            "reason": reason,
            "model": req.model,
        }),
    })
    .await
}
