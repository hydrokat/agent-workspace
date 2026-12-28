//! OS sandbox wrapper for Foundry host check commands.
//!
//! Uses `sandbox-exec` on macOS (deprecated by Apple, still enforced on current macOS)
//! and `bwrap` (bubblewrap) on Linux. Callers must probe at runtime rather than assume
//! availability: `bwrap` may be missing or blocked by unprivileged user namespace policy.
//! Callers must invoke the wrapped command with a cleared environment (`env_clear()`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use crate::foundry::runner::tree_guard::RunGuard;

const SEATBELT_BIN: &str = "/usr/bin/sandbox-exec";
const BWRAP_CANDIDATES: &[&str] = &["/usr/bin/bwrap", "/bin/bwrap", "bwrap"];

const TOOLCHAIN_SUBDIRS: &[&str] = &[
    ".rustup",
    ".cargo/bin",
    ".nvm",
    ".pyenv",
    ".local/bin",
    ".asdf",
    ".volta",
    ".fnm",
];
const CACHE_SUBDIRS: &[&str] = &[
    ".cargo/registry",
    ".cargo/git",
    ".npm",
    ".cache/pip",
    ".cache/go-build",
    ".cache/yarn",
    ".cache/pnpm",
];
const CARGO_DENIED_SUBPATHS: &[&str] = &[
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".cargo/config",
    ".cargo/config.toml",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxKind {
    Seatbelt,
    Bubblewrap,
}

impl SandboxKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Seatbelt => "sandbox-exec",
            Self::Bubblewrap => "bwrap",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxStatus {
    Available(SandboxKind),
    Unavailable { reason: String },
}

#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub worktree: PathBuf,
    pub private_tmp: PathBuf,
    pub home: Option<PathBuf>,
    pub git_common_dir: Option<PathBuf>,
    pub readonly_paths: Vec<PathBuf>,
    pub writable_caches: Vec<PathBuf>,
    pub denied_read_paths: Vec<PathBuf>,
    pub allow_network: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_overrides: Vec<(String, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("check command is empty")]
    EmptyCommand,
    #[error("path is not valid UTF-8 or contains control characters: {0}")]
    InvalidPath(String),
    #[error("failed to resolve path {}: {reason}", path.display())]
    PathResolution { path: PathBuf, reason: String },
    #[error("failed to prepare sandbox directory {}: {reason}", path.display())]
    Setup { path: PathBuf, reason: String },
    #[error("no working sandbox binary found: {0}")]
    Unavailable(String),
}

pub fn default_policy(worktree: &Path, private_tmp: &Path, allow_network: bool) -> SandboxPolicy {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut readonly_paths = Vec::new();
    let mut writable_caches = Vec::new();
    let mut denied_read_paths = Vec::new();

    if let Some(ref h) = home {
        for rel in TOOLCHAIN_SUBDIRS {
            let candidate = h.join(rel);
            if candidate.exists() {
                readonly_paths.push(candidate);
            }
        }
        for rel in CACHE_SUBDIRS {
            let candidate = h.join(rel);
            if candidate.exists() {
                writable_caches.push(candidate);
            }
        }
        for secret in CARGO_DENIED_SUBPATHS {
            let candidate = h.join(secret);
            if candidate.exists() {
                denied_read_paths.push(candidate);
            }
        }
    }

    let git_common_dir = if worktree.join(".git").exists() {
        RunGuard::git_dir(worktree).ok()
    } else {
        None
    };

    SandboxPolicy {
        worktree: worktree.to_path_buf(),
        private_tmp: private_tmp.to_path_buf(),
        home,
        git_common_dir,
        readonly_paths,
        writable_caches,
        denied_read_paths,
        allow_network,
    }
}

pub fn probe() -> SandboxStatus {
    if cfg!(target_os = "macos") {
        if !is_executable_file(Path::new(SEATBELT_BIN)) {
            return SandboxStatus::Unavailable {
                reason: format!("{SEATBELT_BIN} is missing"),
            };
        }
        return verify_sandbox_enforcement(SandboxKind::Seatbelt);
    }
    if cfg!(target_os = "linux") {
        if find_bwrap().is_none() {
            return SandboxStatus::Unavailable {
                reason: "bwrap is missing".to_string(),
            };
        }
        return verify_sandbox_enforcement(SandboxKind::Bubblewrap);
    }
    SandboxStatus::Unavailable {
        reason: "this platform has no supported check sandbox".to_string(),
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_bwrap() -> Option<PathBuf> {
    for candidate in BWRAP_CANDIDATES {
        if candidate.starts_with('/') {
            let path = Path::new(candidate);
            if is_executable_file(path) {
                return Some(path.to_path_buf());
            }
        } else if let Some(found) = find_in_path(candidate) {
            return Some(found);
        }
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn create_private_dir(path: &Path) -> Result<(), SandboxError> {
    fs::create_dir_all(path).map_err(|e| SandboxError::Setup {
        path: path.to_path_buf(),
        reason: e.to_string(),
    })?;
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Runs a real benign command, a blocked read inside a writable cache
/// (`denied_read_paths` masking), and a blocked write outside the worktree so
/// we verify kernel enforcement instead of trusting binary existence alone.
fn verify_sandbox_enforcement(kind: SandboxKind) -> SandboxStatus {
    let root = std::env::temp_dir().join(format!(
        "foundry-sb-probe-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let worktree = root.join("wt");
    let fake_home = root.join("home");
    let fake_cache = root.join("cache");
    let private_tmp = root.join("tmp");
    let sentinel = fake_cache.join("sentinel");
    let outside_write = root.join("probe-write-blocked");
    let setup = (|| -> Result<(), SandboxError> {
        create_private_dir(&root)?;
        for d in [&worktree, &fake_home, &fake_cache, &private_tmp] {
            create_private_dir(d)?;
        }
        fs::write(&sentinel, "foundry-sandbox-probe").map_err(|e| SandboxError::Setup {
            path: sentinel.clone(),
            reason: e.to_string(),
        })
    })();
    if let Err(err) = setup {
        let _ = fs::remove_dir_all(&root);
        return SandboxStatus::Unavailable {
            reason: format!("failed to prepare sandbox probe: {err}"),
        };
    }

    let policy = SandboxPolicy {
        worktree: worktree.clone(),
        private_tmp: private_tmp.clone(),
        home: Some(fake_home),
        git_common_dir: None,
        readonly_paths: Vec::new(),
        writable_caches: vec![fake_cache],
        denied_read_paths: vec![sentinel.clone()],
        allow_network: false,
    };

    let result = (|| -> Result<(), String> {
        let ok_wrapped = wrap(kind, &policy, &["/usr/bin/true".to_string()])
            .map_err(|e| format!("failed to build {} probe: {e}", kind.label()))?;
        let ok_status = run_probe_cmd(&ok_wrapped, &worktree)?;
        if !ok_status.success() {
            return Err(format!(
                "{} failed to run /usr/bin/true (status {ok_status})",
                kind.label()
            ));
        }

        let cat = if is_executable_file(Path::new("/bin/cat")) {
            "/bin/cat"
        } else {
            "/usr/bin/cat"
        };
        let deny_wrapped = wrap(
            kind,
            &policy,
            &[cat.to_string(), sentinel.to_string_lossy().into_owned()],
        )
        .map_err(|e| format!("failed to build {} deny probe: {e}", kind.label()))?;
        let deny_out = probe_command(&deny_wrapped, &worktree)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .map_err(|e| format!("{} probe spawn failed: {e}", kind.label()))?;
        if deny_out.status.success() || !deny_out.stdout.is_empty() {
            return Err(format!(
                "{} did not block reading a denied path inside a writable cache",
                kind.label()
            ));
        }

        let touch = if is_executable_file(Path::new("/usr/bin/touch")) {
            "/usr/bin/touch"
        } else {
            "/bin/touch"
        };
        let write_wrapped = wrap(
            kind,
            &policy,
            &[
                touch.to_string(),
                outside_write.to_string_lossy().into_owned(),
            ],
        )
        .map_err(|e| format!("failed to build {} write probe: {e}", kind.label()))?;
        let write_status = run_probe_cmd(&write_wrapped, &worktree)?;
        if write_status.success() || outside_write.exists() {
            return Err(format!(
                "{} did not block writing outside the worktree",
                kind.label()
            ));
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&root);
    match result {
        Ok(()) => SandboxStatus::Available(kind),
        Err(reason) => SandboxStatus::Unavailable { reason },
    }
}

fn probe_command(wrapped: &WrappedCommand, cwd: &Path) -> Command {
    let mut cmd = Command::new(&wrapped.program);
    cmd.args(&wrapped.args)
        .current_dir(cwd)
        .env_clear()
        .envs(wrapped.env_overrides.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd
}

fn run_probe_cmd(wrapped: &WrappedCommand, cwd: &Path) -> Result<std::process::ExitStatus, String> {
    probe_command(wrapped, cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("{} probe spawn failed: {e}", wrapped.program.display()))
}

pub fn wrap(
    kind: SandboxKind,
    policy: &SandboxPolicy,
    argv: &[String],
) -> Result<WrappedCommand, SandboxError> {
    if argv.is_empty() {
        return Err(SandboxError::EmptyCommand);
    }

    let private_tmp = canonicalize_or_resolve(&policy.private_tmp)?;
    let env_overrides = build_env_overrides(policy, &private_tmp)?;

    match kind {
        SandboxKind::Seatbelt => {
            let profile = build_seatbelt_profile(policy)?;
            let mut args = vec!["-p".to_string(), profile];
            args.extend(argv.iter().cloned());
            Ok(WrappedCommand {
                program: PathBuf::from(SEATBELT_BIN),
                args,
                env_overrides,
            })
        }
        SandboxKind::Bubblewrap => {
            let program = find_bwrap()
                .ok_or_else(|| SandboxError::Unavailable("bwrap is missing".to_string()))?;
            let args = build_bwrap_args(policy, argv)?;
            Ok(WrappedCommand {
                program,
                args,
                env_overrides,
            })
        }
    }
}

fn build_env_overrides(
    policy: &SandboxPolicy,
    private_tmp: &Path,
) -> Result<Vec<(String, String)>, SandboxError> {
    let private_home = private_tmp.join("home");
    let tmp_dir = private_tmp.join("tmp");
    let empty_forge = private_tmp.join("empty-forge");
    let xdg_cache = private_tmp.join("cache");
    let private_cargo = private_tmp.join("cargo");
    for dir in [
        &private_home,
        &tmp_dir,
        &empty_forge,
        &xdg_cache,
        &private_cargo,
    ] {
        create_private_dir(dir)?;
    }

    let mut overrides = vec![
        ("HOME".to_string(), validate_path_str(&private_home)?),
        ("TMPDIR".to_string(), validate_path_str(&tmp_dir)?),
        ("TMP".to_string(), validate_path_str(&tmp_dir)?),
        ("TEMP".to_string(), validate_path_str(&tmp_dir)?),
        ("XDG_CACHE_HOME".to_string(), validate_path_str(&xdg_cache)?),
        (
            "GH_CONFIG_DIR".to_string(),
            validate_path_str(&empty_forge)?,
        ),
        (
            "GLAB_CONFIG_DIR".to_string(),
            validate_path_str(&empty_forge)?,
        ),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("GIT_SSH_COMMAND".to_string(), "false".to_string()),
        ("GIT_ASKPASS".to_string(), "false".to_string()),
        ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_KEY_0".to_string(),
            "credential.helper".to_string(),
        ),
        ("GIT_CONFIG_VALUE_0".to_string(), String::new()),
    ];

    if let Some(ref home) = policy.home {
        // Symlink only the registry/git cache dirs into a private CARGO_HOME so
        // ~/.cargo/bin, config.toml, and credentials remain unreachable and immutable.
        let mut linked_cargo_cache = false;
        for sub in ["registry", "git"] {
            let real_sub = home.join(".cargo").join(sub);
            if policy.writable_caches.iter().any(|p| p == &real_sub) {
                let link_path = private_cargo.join(sub);
                if !link_path.exists() {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&real_sub, &link_path).map_err(|e| {
                        SandboxError::Setup {
                            path: link_path,
                            reason: e.to_string(),
                        }
                    })?;
                }
                linked_cargo_cache = true;
            }
        }
        if linked_cargo_cache {
            overrides.push(("CARGO_HOME".to_string(), validate_path_str(&private_cargo)?));
        }
        let rustup_home = home.join(".rustup");
        if policy.readonly_paths.iter().any(|p| p == &rustup_home) {
            overrides.push(("RUSTUP_HOME".to_string(), validate_path_str(&rustup_home)?));
        }
        let npm_cache = home.join(".npm");
        if policy.writable_caches.iter().any(|p| p == &npm_cache) {
            overrides.push((
                "npm_config_cache".to_string(),
                validate_path_str(&npm_cache)?,
            ));
        }
        let pip_cache = home.join(".cache/pip");
        if policy.writable_caches.iter().any(|p| p == &pip_cache) {
            overrides.push(("PIP_CACHE_DIR".to_string(), validate_path_str(&pip_cache)?));
        }
    }

    Ok(overrides)
}

/// Builds a macOS Seatbelt (SBPL) profile. Seatbelt applies the last matching rule,
/// so broad denies come first and narrow allowlists/protections follow in order.
pub fn build_seatbelt_profile(policy: &SandboxPolicy) -> Result<String, SandboxError> {
    let worktree = canonicalize_or_resolve(&policy.worktree)?;
    let private_tmp = canonicalize_or_resolve(&policy.private_tmp)?;
    let factory_dir = canonicalize_or_resolve(&worktree.join(".factory"))?;
    let worktree_git = canonicalize_or_resolve(&worktree.join(".git"))?;

    let mut rules = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny appleevent-send)".to_string(),
        "(deny lsopen)".to_string(),
        "(deny mach-lookup (global-name-prefix \"com.apple.security\") (global-name \"com.apple.SecurityServer\") (global-name \"com.apple.secd\") (global-name \"com.apple.CoreAuthentication.agent\") (global-name \"com.apple.CoreAuthentication.daemon\") (global-name \"com.apple.coreservices.launchservicesd\") (global-name \"com.apple.coreservices.appleevents\") (global-name \"com.apple.lsd.modifydb\") (global-name \"com.apple.pasteboard.1\") (global-name \"com.apple.distributed_notifications@Uv3\"))".to_string(),
    ];

    if !policy.allow_network {
        rules.push("(deny network*)".to_string());
        // Separate per-operation loopback rules prevent `(local ip "localhost:*")` from
        // matching outbound connections to remote hosts.
        rules.push("(allow network-bind (local ip \"localhost:*\"))".to_string());
        rules.push("(allow network-inbound (local ip \"localhost:*\"))".to_string());
        rules.push("(allow network-outbound (remote ip \"localhost:*\"))".to_string());
    }
    rules.push("(deny network* (local unix))".to_string());
    rules.push("(deny network* (remote unix))".to_string());
    if policy.allow_network {
        rules.push(
            "(allow network-outbound (remote unix-socket (path-literal \"/var/run/mDNSResponder\")))"
                .to_string(),
        );
    }

    if let Some(ref home) = policy.home {
        let escaped = sbpl_escape(&canonicalize_or_resolve(home)?)?;
        rules.push(format!(
            "(deny file-read-data file-read-xattr (subpath \"{escaped}\"))"
        ));
    }
    if let Ok(sys_tmp) = std::env::temp_dir().canonicalize() {
        let escaped = sbpl_escape(&sys_tmp)?;
        rules.push(format!(
            "(deny file-read-data file-read-xattr (subpath \"{escaped}\"))"
        ));
    }
    if let Some(parent) = worktree.parent()
        && parent.parent().is_some()
        && policy
            .home
            .as_ref()
            .and_then(|h| canonicalize_or_resolve(h).ok())
            .is_none_or(|h| !parent.starts_with(&h))
    {
        let escaped = sbpl_escape(parent)?;
        rules.push(format!(
            "(deny file-read-data file-read-xattr (subpath \"{escaped}\"))"
        ));
    }

    let mut readable = vec![worktree.clone(), private_tmp.clone()];
    if let Some(ref git_dir) = policy.git_common_dir {
        readable.push(canonicalize_or_resolve(git_dir)?);
    }
    for p in policy.readonly_paths.iter().chain(&policy.writable_caches) {
        readable.push(canonicalize_or_resolve(p)?);
    }
    for p in readable {
        let escaped = sbpl_escape(&p)?;
        rules.push(format!(
            "(allow file-read-data file-read-xattr (subpath \"{escaped}\"))"
        ));
    }

    for denied in &policy.denied_read_paths {
        let escaped = sbpl_escape(&canonicalize_or_resolve(denied)?)?;
        rules.push(format!(
            "(deny file-read-data file-read-xattr (subpath \"{escaped}\"))"
        ));
    }

    rules.push("(deny file-write*)".to_string());
    rules.push(
        "(allow file-write-data (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\"))"
            .to_string(),
    );

    for writable in std::iter::once(&worktree)
        .chain(std::iter::once(&private_tmp))
        .chain(policy.writable_caches.iter())
    {
        let escaped = sbpl_escape(&canonicalize_or_resolve(writable)?)?;
        rules.push(format!("(allow file-write* (subpath \"{escaped}\"))"));
    }

    let escaped_factory = sbpl_escape(&factory_dir)?;
    rules.push(format!(
        "(deny file-write* (subpath \"{escaped_factory}\"))"
    ));
    let escaped_wt_git = sbpl_escape(&worktree_git)?;
    rules.push(format!(
        "(deny file-write* (literal \"{escaped_wt_git}\") (subpath \"{escaped_wt_git}\"))"
    ));
    if let Some(ref git_dir) = policy.git_common_dir {
        let escaped_git = sbpl_escape(&canonicalize_or_resolve(git_dir)?)?;
        rules.push(format!("(deny file-write* (subpath \"{escaped_git}\"))"));
    }
    for denied in &policy.denied_read_paths {
        let escaped = sbpl_escape(&canonicalize_or_resolve(denied)?)?;
        rules.push(format!("(deny file-write* (subpath \"{escaped}\"))"));
    }

    Ok(rules.join("\n"))
}

pub fn build_bwrap_args(
    policy: &SandboxPolicy,
    argv: &[String],
) -> Result<Vec<String>, SandboxError> {
    if argv.is_empty() {
        return Err(SandboxError::EmptyCommand);
    }

    let worktree = canonicalize_or_resolve(&policy.worktree)?;
    let private_tmp = canonicalize_or_resolve(&policy.private_tmp)?;

    let mut args = vec![
        "--die-with-parent".to_string(),
        "--new-session".to_string(),
        "--unshare-pid".to_string(),
        "--unshare-ipc".to_string(),
        "--unshare-uts".to_string(),
    ];
    if !policy.allow_network {
        args.push("--unshare-net".to_string());
    }

    for sys in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"] {
        let p = Path::new(sys);
        let Ok(meta) = fs::symlink_metadata(p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(p) {
                args.push("--symlink".to_string());
                args.push(validate_path_str(&target)?);
                args.push(sys.to_string());
            }
        } else {
            args.push("--ro-bind".to_string());
            args.push(sys.to_string());
            args.push(sys.to_string());
        }
    }

    // systemd-resolved points /etc/resolv.conf into /run/systemd/resolve/*.
    if policy.allow_network
        && let Ok(resolv) = Path::new("/etc/resolv.conf").canonicalize()
        && resolv.starts_with("/run")
        && resolv.is_file()
    {
        let s = validate_path_str(&resolv)?;
        args.extend(["--ro-bind".to_string(), s.clone(), s]);
    }

    args.extend([
        "--proc".to_string(),
        "/proc".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
    ]);

    if let Some(ref home) = policy.home {
        let h = canonicalize_or_resolve(home)?;
        args.push("--tmpfs".to_string());
        args.push(validate_path_str(&h)?);
    }

    let tmp_str = validate_path_str(&private_tmp)?;
    args.extend(["--bind".to_string(), tmp_str.clone(), tmp_str]);

    for ro in &policy.readonly_paths {
        let p = canonicalize_or_resolve(ro)?;
        if p.exists() {
            let s = validate_path_str(&p)?;
            args.extend(["--ro-bind".to_string(), s.clone(), s]);
        }
    }

    for rw in &policy.writable_caches {
        let p = canonicalize_or_resolve(rw)?;
        if p.exists() {
            let s = validate_path_str(&p)?;
            args.extend(["--bind".to_string(), s.clone(), s]);
        }
    }

    let wt_str = validate_path_str(&worktree)?;
    args.extend(["--bind".to_string(), wt_str.clone(), wt_str.clone()]);

    if let Some(ref git_dir) = policy.git_common_dir {
        let g = canonicalize_or_resolve(git_dir)?;
        if g.exists() {
            let s = validate_path_str(&g)?;
            args.extend(["--ro-bind".to_string(), s.clone(), s]);
        }
    }

    let factory_dir = worktree.join(".factory");
    if factory_dir.exists() {
        let s = validate_path_str(&factory_dir)?;
        args.extend(["--ro-bind".to_string(), s.clone(), s]);
    }
    let worktree_git = worktree.join(".git");
    if worktree_git.exists() {
        let s = validate_path_str(&worktree_git)?;
        args.extend(["--ro-bind".to_string(), s.clone(), s]);
    }

    for denied in &policy.denied_read_paths {
        let p = canonicalize_or_resolve(denied)?;
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        let s = validate_path_str(&p)?;
        if meta.is_dir() {
            args.extend(["--tmpfs".to_string(), s]);
        } else {
            args.extend(["--ro-bind".to_string(), "/dev/null".to_string(), s]);
        }
    }

    args.extend(["--chdir".to_string(), wt_str, "--".to_string()]);
    args.extend(argv.iter().cloned());
    Ok(args)
}

fn canonicalize_or_resolve(path: &Path) -> Result<PathBuf, SandboxError> {
    let resolved = if path.exists() {
        path.canonicalize()
            .map_err(|e| SandboxError::PathResolution {
                path: path.to_path_buf(),
                reason: e.to_string(),
            })?
    } else if let Some(parent) = path.parent()
        && let Some(name) = path.file_name()
        && parent.exists()
    {
        parent
            .canonicalize()
            .map_err(|e| SandboxError::PathResolution {
                path: parent.to_path_buf(),
                reason: e.to_string(),
            })?
            .join(name)
    } else {
        path.to_path_buf()
    };
    let _ = validate_path_str(&resolved)?;
    Ok(resolved)
}

fn validate_path_str(path: &Path) -> Result<String, SandboxError> {
    let s = path
        .to_str()
        .ok_or_else(|| SandboxError::InvalidPath(path.to_string_lossy().into_owned()))?;
    if s.chars().any(char::is_control) {
        return Err(SandboxError::InvalidPath(s.to_string()));
    }
    Ok(s.to_string())
}

fn sbpl_escape(path: &Path) -> Result<String, SandboxError> {
    let s = validate_path_str(path)?;
    Ok(s.replace('\\', "\\\\").replace('"', "\\\""))
}
