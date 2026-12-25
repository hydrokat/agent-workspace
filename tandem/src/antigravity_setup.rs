//! Installs what the Foundry's Gemini roles need: `uv`, a Python of tandem's own, the
//! Antigravity SDK at its locked version, and the `agy` CLI.
//!
//! Everything but `agy` goes into tandem's state folder. `agy` goes where its own installer
//! puts it, so that the user can sign in with it; nothing here signs in.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::{Mutex, watch};

use crate::agent_setup::{
    Check, SetupError, Step, private_dir, private_file, private_tree, put, sdk_version,
};
use crate::foundry::runner::env::login_env;
use crate::foundry::runner::provider::{find_agy, find_tool};
use crate::foundry::runner::sidecar::SidecarCommand;
use crate::foundry::store::repo::sha256_hex;
use crate::versions::{is_at_least, parse_version};

const UV_VERSION: &str = "0.13.6";
/// An older `uv` of the user's is left alone and not used.
const MIN_UV: &str = "0.13.0";
/// The oldest `agy` the Foundry was checked with.
const MIN_AGY: &str = "1.6.4";
const PYTHON: &str = "3.13";
const AGY_INSTALLER: &str = "https://antigravity.google/cli/install.sh";
const STEP_TIMEOUT: Duration = Duration::from_secs(600);
/// Holds the lockfile's digest once everything it names is installed.
const MARKER: &str = "installed";
const VENV_PYTHON: &str = ".venv/bin/python";
const LAUNCHER: &str = "launch.py";
const LOCK: &str = "uv.lock";
const RETRY: &str = "run tandem agent-setup --antigravity";
/// What the installers may see of the user's environment, besides a cleaned `PATH`.
const PASSED_ON: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "LANG",
    "TMPDIR",
];

macro_rules! sidecar_files {
    ($($name:literal),* $(,)?) => {
        /// The sidecar's files, as they are embedded in a release.
        pub const FILES: &[&str] = &[$($name),*];
        #[cfg(all(embed_agent, unix))]
        const EMBEDDED: &[(&str, &[u8])] =
            &[$(($name, include_bytes!(concat!("../sidecar-antigravity/", $name)))),*];
    };
}

sidecar_files!(
    "launch.py",
    "pyproject.toml",
    "uv.lock",
    "tandem_antigravity/__init__.py",
    "tandem_antigravity/main.py",
    "tandem_antigravity/policy.py",
    "tandem_antigravity/protocol.py",
    "tandem_antigravity/redact.py",
    "tandem_antigravity/run.py",
    "tandem_antigravity/tools.py",
);

/// The sidecar's files by name.
#[derive(Debug, Clone, Copy)]
pub struct Payload<'a> {
    pub files: &'a [(&'a str, &'a [u8])],
}

impl Payload<'_> {
    fn digest(&self) -> String {
        let lock = self.files.iter().find(|(name, _)| *name == LOCK);
        sha256_hex(lock.map_or(&[], |(_, bytes)| bytes))
    }
}

/// What a release build holds. `None` in a development build, and on Windows, where the
/// sidecar does not run.
pub fn embedded() -> Option<Payload<'static>> {
    #[cfg(all(embed_agent, unix))]
    {
        Some(Payload { files: EMBEDDED })
    }
    #[cfg(not(all(embed_agent, unix)))]
    {
        None
    }
}

/// The folder for `payload`, named after its content: an install takes about 300 MB, and
/// most releases of tandem do not change it.
pub fn antigravity_dir(state: &Path, payload: &Payload<'_>) -> PathBuf {
    let listing: Vec<String> = payload
        .files
        .iter()
        .map(|(name, bytes)| format!("{name} {}", sha256_hex(bytes)))
        .collect();
    let digest = sha256_hex(listing.join("\n").as_bytes());
    state.join("antigravity").join(&digest[..16])
}

pub fn default_dir(payload: &Payload<'_>) -> PathBuf {
    antigravity_dir(&crate::registry::resolve_state_dir(), payload)
}

/// A file and the checksum it must have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    pub sha256: String,
}

/// The `uv` release for this computer, with the checksum GitHub lists for it.
fn uv_download() -> Option<Download> {
    let (triple, sha256) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => (
            "aarch64-apple-darwin",
            "60fbd5c8a1ed681845eea28d9d622fcde03c51e91a43465b64a1e17db1ed3472",
        ),
        ("macos", "x86_64") => (
            "x86_64-apple-darwin",
            "63ba17fdda55ad1a230d4b37fc6017ffa10c23688c83818bd3bfdf914c652a02",
        ),
        ("linux", "aarch64") => (
            "aarch64-unknown-linux-musl",
            "819692e404d23e5aae6bc44c0e260f1f5492fd1910ab4693b2c650f926dbe800",
        ),
        ("linux", "x86_64") => (
            "x86_64-unknown-linux-musl",
            "5d61f26b6c7213779eda90edc6971ea6b0b796bfb8d49a574c8ad69b59838548",
        ),
        _ => return None,
    };
    Some(Download {
        url: format!(
            "https://github.com/astral-sh/uv/releases/download/{UV_VERSION}/uv-{triple}.tar.gz"
        ),
        sha256: sha256.to_string(),
    })
}

/// What an install ended with. One part can work without the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub sdk: Result<SidecarCommand, String>,
    pub agy: Result<PathBuf, String>,
}

pub struct Setup<'a> {
    pub dir: PathBuf,
    pub payload: Payload<'a>,
    /// Programs in here are never used.
    pub workspace: PathBuf,
    pub host_env: &'a [(String, String)],
    pub uv: Option<Download>,
    pub agy_installer: String,
    /// The limit for each step.
    pub timeout: Duration,
    /// Told what is being done.
    pub report: &'a (dyn Fn(&str) + Sync),
}

fn failed(step: &'static str, detail: impl Into<String>) -> SetupError {
    SetupError::Failed {
        step,
        detail: detail.into(),
    }
}

fn var<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

fn at_least(version: &str, minimum: &str) -> bool {
    match (parse_version(version), parse_version(minimum)) {
        (Some(found), Some(wanted)) => is_at_least(&found, &wanted),
        _ => false,
    }
}

/// Refuses a link where a real file or folder belongs.
fn refuse_link(path: &Path) -> Result<(), SetupError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => Err(SetupError::Unsafe(path.to_path_buf())),
        _ => Ok(()),
    }
}

fn sidecar_command(dir: &Path) -> SidecarCommand {
    SidecarCommand {
        program: dir.join(VENV_PYTHON),
        args: vec!["-IB".to_string(), dir.join(LAUNCHER).display().to_string()],
    }
}

fn is_installed(dir: &Path, payload: &Payload<'_>) -> bool {
    fs::read_to_string(dir.join(MARKER)).is_ok_and(|seen| seen == payload.digest())
        && dir.join(VENV_PYTHON).is_file()
}

impl<'a> Setup<'a> {
    pub fn new(
        payload: Payload<'a>,
        workspace: &Path,
        host_env: &'a [(String, String)],
        report: &'a (dyn Fn(&str) + Sync),
    ) -> Self {
        Self {
            dir: default_dir(&payload),
            payload,
            workspace: workspace.to_path_buf(),
            host_env,
            uv: uv_download(),
            agy_installer: AGY_INSTALLER.to_string(),
            timeout: STEP_TIMEOUT,
            report,
        }
    }

    /// Installs what is missing. A second process waits for the first.
    pub fn install(&self) -> Installed {
        let _lock = match self.lock() {
            Ok(lock) => lock,
            Err(error) => {
                return Installed {
                    sdk: Err(error.to_string()),
                    agy: Err(error.to_string()),
                };
            }
        };
        Installed {
            sdk: self.install_sdk().map_err(|e| e.to_string()),
            agy: self.install_agy().map_err(|e| e.to_string()),
        }
    }

    fn lock(&self) -> Result<fs::File, SetupError> {
        private_tree(&self.dir)?;
        let path = self.dir.join("setup.lock");
        refuse_link(&path)?;
        let lock = private_file().create(true).truncate(false).open(path)?;
        lock.lock()?;
        private_dir(&self.home())?;
        Ok(lock)
    }

    /// A home folder for the installers, so that none of them can change the user's shell
    /// profile or read their settings.
    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn env(&self, home: &Path) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = self
            .host_env
            .iter()
            .filter(|(name, _)| PASSED_ON.contains(&name.as_str()))
            .cloned()
            .collect();
        env.push(("PATH".into(), self.path()));
        env.push(("HOME".into(), home.display().to_string()));
        env
    }

    /// The user's `PATH` without the workspace's own folders.
    fn path(&self) -> String {
        let workspace = self
            .workspace
            .canonicalize()
            .unwrap_or_else(|_| self.workspace.clone());
        let kept = std::env::split_paths(var(self.host_env, "PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .filter(|dir| dir.canonicalize().is_ok_and(|d| !d.starts_with(&workspace)));
        std::env::join_paths(kept)
            .ok()
            .and_then(|path| path.into_string().ok())
            .unwrap_or_default()
    }

    fn tool(&self, name: &'static str) -> Result<PathBuf, SetupError> {
        find_tool(name, &self.path(), &[], &self.workspace)
            .ok_or_else(|| failed(name, "it is needed for the install and is not on PATH"))
    }

    fn user_home(&self) -> Option<PathBuf> {
        var(self.host_env, "HOME").map(PathBuf::from)
    }

    fn run(
        &self,
        name: &'static str,
        program: &Path,
        args: &[&str],
        env: &[(String, String)],
    ) -> Result<String, SetupError> {
        Step {
            name,
            program,
            args,
            dir: &self.dir,
            env: Some(env),
            timeout: self.timeout,
        }
        .run()
    }

    fn version(&self, program: &Path, env: &[(String, String)]) -> Option<String> {
        let said = self.run("--version", program, &["--version"], env).ok()?;
        parse_version(&said).map(|v| v.text())
    }

    /// Fetches `url` over HTTPS. Without `follow`, a redirect is an error.
    fn fetch(
        &self,
        name: &'static str,
        url: &str,
        to: &Path,
        follow: bool,
    ) -> Result<(), SetupError> {
        let curl = self.tool("curl")?;
        let to = to.display().to_string();
        let mut args = vec![
            "-q",
            "-fsS",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "20",
            "-w",
            "%{http_code}",
            "-o",
            &to,
        ];
        if follow {
            args.extend(["-L", "--proto-redir", "=https", "--max-redirs", "5"]);
        }
        args.push(url);
        let code = self.run(name, &curl, &args, &self.env(&self.home()))?;
        match code.trim() {
            "200" => Ok(()),
            other => Err(failed(name, format!("the server answered {other}"))),
        }
    }

    fn write_files(&self) -> Result<(), SetupError> {
        for name in ["uv", "python", ".venv", "cache"] {
            refuse_link(&self.dir.join(name))?;
        }
        for (name, bytes) in self.payload.files {
            let path = self.dir.join(name);
            if let Some(parent) = path.parent().filter(|parent| *parent != self.dir) {
                private_dir(parent)?;
            }
            put(&path, bytes)?;
        }
        Ok(())
    }

    fn install_sdk(&self) -> Result<SidecarCommand, SetupError> {
        self.write_files()?;
        let command = sidecar_command(&self.dir);
        if is_installed(&self.dir, &self.payload) {
            return Ok(command);
        }
        let _ = fs::remove_file(self.dir.join(MARKER));
        let uv = self.uv()?;
        let mut env = self.env(&self.home());
        for (name, folder) in [
            ("UV_PYTHON_INSTALL_DIR", "python"),
            ("UV_CACHE_DIR", "cache"),
        ] {
            env.push((name.into(), self.dir.join(folder).display().to_string()));
        }
        (self.report)("Installing Python for Antigravity");
        self.run(
            "installing Python",
            &uv,
            &[
                "python",
                "install",
                PYTHON,
                "--no-bin",
                "--no-config",
                "--no-progress",
            ],
            &env,
        )?;
        (self.report)("Installing the Antigravity SDK");
        self.run(
            "installing the Antigravity SDK",
            &uv,
            &[
                "sync",
                "--frozen",
                "--no-dev",
                "--no-build",
                "--no-config",
                "--no-progress",
                "--managed-python",
                "--python",
                PYTHON,
                "--compile-bytecode",
            ],
            &env,
        )?;
        let _ = fs::remove_dir_all(self.dir.join("cache"));
        (self.report)("Checking the Antigravity SDK");
        self.check_sdk()?;
        put(&self.dir.join(MARKER), self.payload.digest().as_bytes())?;
        Ok(command)
    }

    fn check_sdk(&self) -> Result<String, SetupError> {
        let command = sidecar_command(&self.dir);
        let mut args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        args.push("--self-check");
        let env = self.env(&self.home());
        sdk_version(&self.run("the agent's check", &command.program, &args, &env)?)
    }

    /// The user's `uv` when it is new enough, or tandem's own.
    fn uv(&self) -> Result<PathBuf, SetupError> {
        let env = self.env(&self.home());
        let usable = |uv: &Path| self.version(uv, &env).is_some_and(|v| at_least(&v, MIN_UV));
        let users: Vec<PathBuf> = self
            .user_home()
            .iter()
            .flat_map(|home| [home.join(".local/bin"), home.join(".cargo/bin")])
            .collect();
        if let Some(uv) = find_tool("uv", &self.path(), &users, &self.workspace)
            && usable(&uv)
        {
            return Ok(uv);
        }
        let own = self.dir.join("uv");
        if own.is_file() && usable(&own) {
            return Ok(own);
        }
        let step = "installing uv";
        let download = self
            .uv
            .as_ref()
            .ok_or_else(|| failed(step, "there is no uv for this computer"))?;
        (self.report)("Installing uv");
        let scratch = Scratch::new(&self.dir)?;
        let archive = scratch.0.join("uv.tar.gz");
        self.fetch(step, &download.url, &archive, true)?;
        if sha256_hex(&fs::read(&archive)?) != download.sha256 {
            return Err(failed(
                step,
                "the download does not have the expected checksum",
            ));
        }
        let folder = download
            .url
            .rsplit('/')
            .next()
            .and_then(|name| name.strip_suffix(".tar.gz"))
            .unwrap_or_default();
        let member = format!("{folder}/uv");
        let (from, to) = (
            archive.display().to_string(),
            scratch.0.display().to_string(),
        );
        self.run(
            step,
            &self.tool("tar")?,
            &["-xzf", &from, "-C", &to, &member],
            &env,
        )?;
        let unpacked = scratch.0.join(&member);
        refuse_link(&unpacked)?;
        fs::rename(&unpacked, &own)?;
        Ok(own)
    }

    fn find_agy(&self) -> Option<PathBuf> {
        let local: Vec<PathBuf> = self
            .user_home()
            .map(|home| home.join(".local/bin"))
            .into_iter()
            .collect();
        find_agy(&self.path(), &local, &self.workspace)
    }

    fn install_agy(&self) -> Result<PathBuf, SetupError> {
        let step = "installing agy";
        let home = self
            .user_home()
            .ok_or_else(|| failed(step, "HOME is not set"))?;
        if self.find_agy().is_none() {
            (self.report)("Installing agy");
            (self.report)(
                "antigravity.google publishes no checksum for agy's installer; the installer \
                 checks what it downloads",
            );
            let scratch = Scratch::new(&self.dir)?;
            let script = scratch.0.join("install.sh");
            self.fetch(step, &self.agy_installer, &script, false)?;
            let (script, target) = (
                script.display().to_string(),
                home.join(".local/bin").display().to_string(),
            );
            let args = [script.as_str(), "--dir", &target];
            self.run(step, &self.tool("bash")?, &args, &self.env(&self.home()))?;
        }
        let agy = self
            .find_agy()
            .ok_or_else(|| failed(step, "its installer did not install it"))?;
        let env = login_env(self.host_env);
        if self
            .version(&agy, &env)
            .is_some_and(|v| at_least(&v, MIN_AGY))
        {
            return Ok(agy);
        }
        (self.report)("Updating agy");
        self.run("updating agy", &agy, &["update"], &env)?;
        match self.version(&agy, &env) {
            Some(version) if at_least(&version, MIN_AGY) => Ok(agy),
            version => Err(failed(
                "updating agy",
                format!(
                    "it is still {}; the Foundry needs {MIN_AGY}",
                    version.as_deref().unwrap_or("unreadable")
                ),
            )),
        }
    }
}

/// A folder for one download, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(dir: &Path) -> Result<Self, SetupError> {
        let path = dir.join(format!("{}.download", uuid::Uuid::new_v4().simple()));
        private_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The lines of `tandem self-check` for a workspace with a Gemini role.
pub fn checks(
    dir: &Path,
    payload: &Payload<'_>,
    workspace: &Path,
    host_env: &[(String, String)],
) -> Vec<Check> {
    let setup = Setup {
        dir: dir.to_path_buf(),
        payload: *payload,
        workspace: workspace.to_path_buf(),
        timeout: Duration::from_secs(30),
        ..Setup::new(*payload, workspace, host_env, &|_| {})
    };
    let sdk = if is_installed(dir, payload) {
        setup.check_sdk().map_err(|e| e.to_string())
    } else {
        Err(format!("not installed: {RETRY}"))
    };
    let agy = setup
        .find_agy()
        .and_then(|agy| {
            let step = Step {
                name: "--version",
                program: &agy,
                args: &["--version"],
                dir: &std::env::temp_dir(),
                env: Some(&login_env(host_env)),
                timeout: Duration::from_secs(10),
            };
            parse_version(&step.run().ok()?).map(|v| v.text())
        })
        .ok_or_else(|| format!("not found: {RETRY}"))
        .and_then(|version| {
            if at_least(&version, MIN_AGY) {
                Ok(version)
            } else {
                Err(format!("{version} is older than {MIN_AGY}: {RETRY}"))
            }
        });
    [("antigravity sdk", sdk), ("agy", agy)]
        .into_iter()
        .map(|(name, found)| match found {
            Ok(version) => Check::passed(name, version),
            Err(why) => Check::failed(name, why),
        })
        .collect()
}

/// Where an install is, for `/settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    NotStarted,
    Installing(String),
    Ready,
    Failed(String),
}

type Install = dyn Fn(&(dyn Fn(&str) + Sync)) -> Installed + Send + Sync;

/// Runs one install at a time for the Foundry and remembers what worked.
pub struct Installer {
    install: std::sync::Arc<Install>,
    last: Mutex<Option<Installed>>,
    status: watch::Sender<Status>,
}

impl Installer {
    pub fn new(
        install: impl Fn(&(dyn Fn(&str) + Sync)) -> Installed + Send + Sync + 'static,
    ) -> Self {
        Self {
            install: std::sync::Arc::new(install),
            last: Mutex::new(None),
            status: watch::Sender::new(Status::NotStarted),
        }
    }

    /// The installer of a release build; `None` when there is nothing to install from.
    pub fn for_workspace(workspace: &Path, host_env: &[(String, String)]) -> Option<Self> {
        let payload = embedded()?;
        let (workspace, host_env) = (workspace.to_path_buf(), host_env.to_vec());
        Some(Self::new(move |report| {
            Setup::new(payload, &workspace, &host_env, report).install()
        }))
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// What the last install gave, unless one is running.
    pub fn installed(&self) -> Option<Installed> {
        self.last.try_lock().ok()?.clone()
    }

    /// Waits until the SDK, or else `agy`, is there or has failed to install, and passes
    /// each step to `see`.
    pub async fn ensure(&self, needs_sdk: bool, see: impl Fn(&str)) -> Installed {
        let mut status = self.status();
        let work = self.install_missing(needs_sdk);
        tokio::pin!(work);
        loop {
            tokio::select! {
                installed = &mut work => return installed,
                Ok(()) = status.changed() => {
                    if let Status::Installing(step) = &*status.borrow_and_update() {
                        see(step);
                    }
                }
            }
        }
    }

    async fn install_missing(&self, needs_sdk: bool) -> Installed {
        let mut last = self.last.lock().await;
        if let Some(installed) = &*last
            && (if needs_sdk {
                installed.sdk.is_ok()
            } else {
                installed.agy.is_ok()
            })
        {
            return installed.clone();
        }
        let (install, status) = (self.install.clone(), self.status.clone());
        let work = tokio::task::spawn_blocking(move || {
            install(&|step| {
                status.send_replace(Status::Installing(step.to_string()));
            })
        });
        let installed = work.await.unwrap_or_else(|_| Installed {
            sdk: Err("the install stopped".into()),
            agy: Err("the install stopped".into()),
        });
        self.status
            .send_replace(match (&installed.sdk, &installed.agy) {
                (Ok(_), Ok(_)) => Status::Ready,
                (Err(why), _) | (_, Err(why)) => Status::Failed(why.clone()),
            });
        *last = Some(installed.clone());
        installed
    }
}
