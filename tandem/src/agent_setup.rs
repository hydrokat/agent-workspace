//! The Foundry's agent as installed by a released `tandem`: the executable holds
//! the sidecar's script, `package.json` and `bun.lock`; Bun comes from bun.com,
//! the Agent SDK from npm and Claude Code is the user's own.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const SCRIPT: &str = "tandem-agent.js";
/// Holds the lockfile's digest once its packages are installed.
const MARKER: &str = "installed";
const SDK: &str = "node_modules/@anthropic-ai/claude-agent-sdk";
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_ERROR_CHARS: usize = 400;

/// The files the executable holds.
#[derive(Debug, Clone, Copy)]
pub struct Payload<'a> {
    pub script: &'a [u8],
    pub package_json: &'a [u8],
    pub lock: &'a [u8],
}

/// What a release build holds; `None` in a development build.
pub fn embedded() -> Option<Payload<'static>> {
    #[cfg(embed_agent)]
    {
        Some(Payload {
            script: include_bytes!(env!("TANDEM_AGENT_SCRIPT")),
            package_json: include_bytes!("../sidecar/package.json"),
            lock: include_bytes!("../sidecar/bun.lock"),
        })
    }
    #[cfg(not(embed_agent))]
    {
        None
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("could not set up the Foundry agent: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0} is not a plain file or folder of yours; remove it and try again")]
    Unsafe(PathBuf),
    #[error("{0} did not finish in time")]
    Timeout(&'static str),
    #[error("{step} failed: {detail}")]
    Failed { step: &'static str, detail: String },
}

pub fn agent_dir(state: &Path, version: &str) -> PathBuf {
    state.join("agent").join(version)
}

/// Creates `dir` private to the user, or checks that it is.
pub(crate) fn private_dir(dir: &Path) -> Result<(), SetupError> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = fs::symlink_metadata(dir)?;
    #[cfg(unix)]
    let ours = std::os::unix::fs::MetadataExt::uid(&meta) == nix::unistd::getuid().as_raw();
    #[cfg(not(unix))]
    let ours = true;
    if !meta.is_dir() || !ours {
        return Err(SetupError::Unsafe(dir.to_path_buf()));
    }
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

pub(crate) fn private_tree(dir: &Path) -> Result<(), SetupError> {
    if let Some(parent) = dir.parent() {
        if let Some(state) = parent.parent() {
            fs::create_dir_all(state)?;
        }
        private_dir(parent)?;
    }
    private_dir(dir)
}

pub(crate) fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Makes `path` hold `bytes`; says whether it had to be written.
pub(crate) fn put(path: &Path, bytes: &[u8]) -> Result<bool, SetupError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(SetupError::Unsafe(path.to_path_buf())),
        Ok(_) if fs::read(path)? == bytes => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut file = private_file().create_new(true).open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    Ok(true)
}

/// Makes the files in `dir` the ones the executable holds, and returns the names
/// of those it wrote. A changed file is replaced; a link is refused.
pub fn write_files(dir: &Path, payload: &Payload<'_>) -> Result<Vec<&'static str>, SetupError> {
    private_tree(dir)?;
    let mut written = Vec::new();
    for (name, bytes) in [
        (SCRIPT, payload.script),
        ("package.json", payload.package_json),
        ("bun.lock", payload.lock),
    ] {
        if put(&dir.join(name), bytes)? {
            written.push(name);
        }
    }
    Ok(written)
}

/// One program to run while setting up.
pub(crate) struct Step<'a> {
    pub name: &'static str,
    pub program: &'a Path,
    pub args: &'a [&'a str],
    pub dir: &'a Path,
    /// The whole environment, instead of tandem's own. The program then also gets its own
    /// process group, so its children are stopped with it.
    pub env: Option<&'a [(String, String)]>,
    pub timeout: Duration,
}

impl Step<'_> {
    /// Runs the program, stopped after `timeout`; returns its standard output.
    pub(crate) fn run(&self) -> Result<String, SetupError> {
        let out = tempfile_in(self.dir)?;
        let err = tempfile_in(self.dir)?;
        let mut command = Command::new(self.program);
        command
            .args(self.args)
            .current_dir(self.dir)
            .stdin(Stdio::null())
            .stdout(out.0.try_clone()?)
            .stderr(err.0.try_clone()?);
        if let Some(env) = self.env {
            command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        let mut child = command.spawn()?;
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                #[cfg(unix)]
                if self.env.is_some()
                    && let Ok(group) = i32::try_from(child.id())
                {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(group),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(SetupError::Timeout(self.name));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if status.success() {
            return out.text();
        }
        let text = crate::sanitize::clean(&err.text()?);
        let skip = text.chars().count().saturating_sub(MAX_ERROR_CHARS);
        let detail: String = text.chars().skip(skip).collect();
        Err(SetupError::Failed {
            step: self.name,
            detail: detail.trim().to_string(),
        })
    }
}

fn run_bun(
    bun: &Path,
    dir: &Path,
    args: &[&str],
    step: &'static str,
    timeout: Duration,
) -> Result<String, SetupError> {
    Step {
        name: step,
        program: bun,
        args,
        dir,
        env: None,
        timeout,
    }
    .run()
}

/// A scratch file for a child's output, removed when dropped: a pipe would block
/// a child that says more than it holds.
struct Scratch(File, PathBuf);

impl Scratch {
    fn text(&self) -> Result<String, SetupError> {
        let mut text = String::new();
        File::open(&self.1)?
            .take(1024 * 1024)
            .read_to_string(&mut text)?;
        Ok(text)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.1);
    }
}

fn tempfile_in(dir: &Path) -> Result<Scratch, SetupError> {
    let path = dir.join(format!("{}.out", uuid::Uuid::new_v4().simple()));
    let file = private_file().create_new(true).open(&path)?;
    Ok(Scratch(file, path))
}

/// Writes the files, installs the locked packages once, and has the agent check
/// itself. A second process waits for the first.
pub fn setup(
    dir: &Path,
    payload: &Payload<'_>,
    bun: &Path,
    timeout: Duration,
) -> Result<(), SetupError> {
    private_tree(dir)?;
    let lock = private_file()
        .create(true)
        .truncate(false)
        .open(dir.join("setup.lock"))?;
    lock.lock()?;
    write_files(dir, payload)?;
    let digest = crate::foundry::store::repo::sha256_hex(payload.lock);
    let marker = dir.join(MARKER);
    let done =
        fs::read_to_string(&marker).is_ok_and(|seen| seen == digest) && dir.join(SDK).is_dir();
    if !done {
        let _ = fs::remove_file(&marker);
        run_bun(
            bun,
            dir,
            &[
                "install",
                "--frozen-lockfile",
                "--production",
                "--omit=optional",
            ],
            "bun install",
            timeout,
        )?;
    }
    check_agent(dir, bun, timeout)?;
    put(&marker, digest.as_bytes())?;
    Ok(())
}

/// Asks the installed agent to check itself.
pub fn check_agent(dir: &Path, bun: &Path, timeout: Duration) -> Result<String, SetupError> {
    let said = run_bun(
        bun,
        dir,
        &[SCRIPT, "--self-check"],
        "the agent's check",
        timeout,
    )?;
    sdk_version(&said)
}

/// The SDK version in an agent's answer to `--self-check`.
pub(crate) fn sdk_version(said: &str) -> Result<String, SetupError> {
    said.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["type"] == "tandem_self_check")
        .and_then(|line| line["sdk_version"].as_str().map(str::to_string))
        .ok_or_else(|| SetupError::Failed {
            step: "the agent's check",
            detail: "it did not answer".to_string(),
        })
}

/// Whether the packages of `payload` are installed in `dir`.
pub fn installed(dir: &Path, payload: &Payload<'_>) -> bool {
    let digest = crate::foundry::store::repo::sha256_hex(payload.lock);
    fs::read_to_string(dir.join(MARKER)).is_ok_and(|seen| seen == digest) && dir.join(SDK).is_dir()
}

/// One line of `tandem self-check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

impl Check {
    pub(crate) fn passed(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            ok: true,
            detail: detail.into(),
        }
    }

    pub(crate) fn failed(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            ok: false,
            detail: detail.into(),
        }
    }

    pub fn line(&self) -> String {
        let mark = if self.ok { "✔" } else { "✖" };
        format!("{} {} {mark}", self.name, self.detail)
    }
}

/// What `self-check` looks at.
pub struct Inputs<'a> {
    /// Only what the executable holds, for a build machine with no Bun or Claude.
    pub offline: bool,
    pub version: &'a str,
    pub payload: Option<Payload<'a>>,
    pub dir: PathBuf,
    pub bun: Option<PathBuf>,
    pub claude: Option<PathBuf>,
    /// `TANDEM_MIN_CLAUDE` of this workspace.
    pub min_claude: Option<String>,
}

fn pinned_sdk(package_json: &[u8]) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_slice(package_json).ok()?;
    parsed["dependencies"]["@anthropic-ai/claude-agent-sdk"]
        .as_str()
        .map(str::to_string)
}

/// Whether the Claude Code that reports `version` is recent enough; the hint to
/// show when it is not.
pub fn claude_too_old(version: &str, minimum: &str) -> Option<String> {
    let found = crate::versions::parse_version(version)?;
    let wanted = crate::versions::parse_version(minimum)?;
    (!crate::versions::is_at_least(&found, &wanted)).then(|| {
        format!(
            "Claude Code {} is older than the {} the Foundry needs: run ./run.sh",
            found.text(),
            wanted.text()
        )
    })
}

/// `TANDEM_MIN_CLAUDE` from the workspace's `min-versions.env`.
pub fn min_claude(workspace: &Path) -> Option<String> {
    let path = workspace.join(".agent-workspace/tandem/min-versions.env");
    fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("TANDEM_MIN_CLAUDE="))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn tool_version(tool: &Path) -> Option<String> {
    let dir = std::env::temp_dir();
    let said = run_bun(
        tool,
        &dir,
        &["--version"],
        "--version",
        Duration::from_secs(10),
    )
    .ok()?;
    crate::versions::parse_version(&said).map(|v| v.text())
}

/// Each part the Foundry needs, in the order it is needed. Prints no environment
/// values and no paths from the environment.
pub fn self_check(inputs: &Inputs<'_>) -> Vec<Check> {
    let mut checks = vec![Check::passed("tandem", inputs.version)];
    let pinned = inputs.payload.and_then(|p| pinned_sdk(p.package_json));
    if inputs.offline {
        checks.push(match (&inputs.payload, &pinned) {
            (Some(payload), Some(sdk)) if !payload.script.is_empty() => {
                Check::passed("agent files", format!("embedded, for agent sdk {sdk}"))
            }
            _ => Check::failed("agent files", "not embedded in this build"),
        });
        return checks;
    }
    let bun = inputs.bun.as_deref().and_then(tool_version);
    checks.push(match &bun {
        Some(version) => Check::passed("bun", version),
        None => Check::failed("bun", "not found: run ./run.sh"),
    });
    match &inputs.payload {
        None => checks.push(Check::passed("agent files", "from the source checkout")),
        Some(payload) => {
            let set_up = installed(&inputs.dir, payload);
            checks.push(if set_up {
                Check::passed("agent files", "installed")
            } else {
                Check::failed("agent files", "not installed: run tandem agent-setup")
            });
            if set_up && let Some(bun) = &inputs.bun {
                checks.push(
                    match check_agent(&inputs.dir, bun, Duration::from_secs(30)) {
                        Ok(sdk) => Check::passed("agent sdk", sdk),
                        Err(error) => Check::failed("agent sdk", error.to_string()),
                    },
                );
            }
        }
    }
    checks.push(match inputs.claude.as_deref().and_then(tool_version) {
        None => Check::failed("claude", "not found: run ./run.sh"),
        Some(version) => match inputs
            .min_claude
            .as_deref()
            .and_then(|minimum| claude_too_old(&version, minimum))
        {
            Some(hint) => Check::failed("claude", hint),
            None => Check::passed("claude", version),
        },
    });
    checks
}
