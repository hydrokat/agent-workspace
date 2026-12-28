use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use serde::{Deserialize, Serialize};

use crate::factory::checks::{CheckKind, ConfirmedChecks, ConfirmedDeploy};

pub const MAX_CHECK_LOG_BYTES: usize = 16 * 1024 * 1024;
const SUMMARY_TAIL_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    pub kind: CheckKind,
    pub argv: Vec<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub log_path: PathBuf,
    pub timed_out: bool,
    pub log_cap_exceeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrap_failed: bool,
}

impl CheckOutcome {
    pub fn passed(&self) -> bool {
        self.exit_code == Some(0)
            && !self.timed_out
            && !self.log_cap_exceeded
            && self.error.is_none()
            && !self.wrap_failed
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CheckRunError {
    #[error("invalid worktree path {}: {reason}", path.display())]
    InvalidWorktree { path: PathBuf, reason: String },
    #[error("refusing symlinked check artifact path {}", path.display())]
    SymlinkPath { path: PathBuf },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

struct LogState {
    file: File,
    bytes_written: usize,
    exceeded: Arc<AtomicBool>,
}

/// A wrapped command produced by an external sandbox runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandWrap {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_overrides: Vec<(String, String)>,
}

/// Runs a sandbox self-probe command in a cleared environment carrying only `PATH`
/// and the wrapper's overrides. Lives in the broker so Foundry modules stay spawn-free.
pub fn run_probe_command(
    wrapped: &CommandWrap,
    cwd: &Path,
    capture_stdout: bool,
) -> std::io::Result<std::process::Output> {
    let mut cmd = Command::new(&wrapped.program);
    cmd.args(&wrapped.args)
        .current_dir(cwd)
        .env_clear()
        .envs(wrapped.env_overrides.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd.output()
}

pub type CheckWrapper<'a> = dyn Fn(&[String]) -> Result<CommandWrap, String> + 'a;

pub fn run_checks(
    config: &ConfirmedChecks,
    kind: CheckKind,
    worktree: &Path,
    artifact_dir: &Path,
    attempt: u32,
) -> Result<Vec<CheckOutcome>, CheckRunError> {
    validate_worktree_dir(worktree)?;

    let checks_dir = artifact_dir.join("checks");
    ensure_real_dir(&checks_dir)?;

    let commands = match kind {
        CheckKind::Test => config.test(),
        CheckKind::Lint => config.lint(),
        CheckKind::Deploy => &[],
    };
    let timeout = Duration::from_secs(config.timeout_secs());
    run_list(
        kind,
        commands,
        worktree,
        &checks_dir,
        attempt,
        timeout,
        None,
    )
}

/// Runs `test`, then `lint`, as [`run_checks`] does, for a caller that holds its
/// own confirmed command lists: the Foundry's host checks.
pub fn run_command_lists(
    test: &[Vec<String>],
    lint: &[Vec<String>],
    timeout: Duration,
    worktree: &Path,
    artifact_dir: &Path,
    attempt: u32,
    wrapper: Option<&CheckWrapper<'_>>,
) -> Result<Vec<CheckOutcome>, CheckRunError> {
    validate_worktree_dir(worktree)?;
    let checks_dir = artifact_dir.join("checks");
    ensure_real_dir(&checks_dir)?;
    let mut outcomes = run_list(
        CheckKind::Test,
        test,
        worktree,
        &checks_dir,
        attempt,
        timeout,
        wrapper,
    )?;
    outcomes.extend(run_list(
        CheckKind::Lint,
        lint,
        worktree,
        &checks_dir,
        attempt,
        timeout,
        wrapper,
    )?);
    Ok(outcomes)
}

fn run_list(
    kind: CheckKind,
    commands: &[Vec<String>],
    worktree: &Path,
    checks_dir: &Path,
    attempt: u32,
    timeout: Duration,
    wrapper: Option<&CheckWrapper<'_>>,
) -> Result<Vec<CheckOutcome>, CheckRunError> {
    let env = build_scrubbed_env();
    let kind_label = match kind {
        CheckKind::Test => "test",
        CheckKind::Lint => "lint",
        CheckKind::Deploy => "deploy",
    };
    let mut outcomes = Vec::with_capacity(commands.len());
    for (idx, argv) in commands.iter().enumerate() {
        let log_path = checks_dir.join(format!("{kind_label}-{}-attempt{attempt}.log", idx + 1));
        let outcome = run_single_check(kind, argv, worktree, &log_path, timeout, &env, wrapper)?;
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

pub fn run_deploy_command(
    config: &ConfirmedDeploy,
    worktree: &Path,
    artifact_dir: &Path,
    attempt: u32,
) -> Result<CheckOutcome, CheckRunError> {
    validate_worktree_dir(worktree)?;

    let checks_dir = artifact_dir.join("checks");
    ensure_real_dir(&checks_dir)?;

    let timeout = Duration::from_secs(config.timeout_secs());
    let env = build_scrubbed_env();
    let log_path = checks_dir.join(format!("deploy-attempt{attempt}.log"));
    run_single_check(
        CheckKind::Deploy,
        config.command(),
        worktree,
        &log_path,
        timeout,
        &env,
        None,
    )
}

fn validate_worktree_dir(worktree: &Path) -> Result<(), CheckRunError> {
    let meta = fs::symlink_metadata(worktree).map_err(|e| CheckRunError::InvalidWorktree {
        path: worktree.to_path_buf(),
        reason: e.to_string(),
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CheckRunError::InvalidWorktree {
            path: worktree.to_path_buf(),
            reason: "worktree must be a real directory".to_string(),
        });
    }
    Ok(())
}

fn ensure_real_dir(dir: &Path) -> Result<(), CheckRunError> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(CheckRunError::SymlinkPath {
                path: dir.to_path_buf(),
            });
        }
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

fn open_log_file(log_path: &Path) -> Result<File, CheckRunError> {
    if let Ok(meta) = fs::symlink_metadata(log_path)
        && meta.file_type().is_symlink()
    {
        return Err(CheckRunError::SymlinkPath {
            path: log_path.to_path_buf(),
        });
    }
    Ok(OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log_path)?)
}

fn build_scrubbed_env() -> BTreeMap<String, String> {
    crate::factory::checks::host_check_env()
}

fn find_run_tests_wrapper(worktree: &Path) -> Option<PathBuf> {
    let candidate = worktree.join(".agents/skills/test-failures/scripts/run_tests.py");
    let meta = fs::symlink_metadata(&candidate).ok()?;
    if meta.is_file() && !meta.file_type().is_symlink() {
        Some(candidate)
    } else {
        None
    }
}

fn run_single_check(
    kind: CheckKind,
    argv: &[String],
    worktree: &Path,
    log_path: &Path,
    timeout: Duration,
    env: &BTreeMap<String, String>,
    wrapper: Option<&CheckWrapper<'_>>,
) -> Result<CheckOutcome, CheckRunError> {
    let test_wrapper =
        if kind == CheckKind::Test && !argv.iter().any(|a| a.contains("run_tests.py")) {
            find_run_tests_wrapper(worktree)
        } else {
            None
        };

    let (base_program, base_args, used_wrapper) = if let Some(ref wrapper_path) = test_wrapper {
        let mut args = vec![
            wrapper_path.to_string_lossy().to_string(),
            "--cwd".to_string(),
            worktree.to_string_lossy().to_string(),
            "--timeout".to_string(),
            timeout.as_secs().max(1).to_string(),
            "--".to_string(),
        ];
        args.extend(argv.iter().cloned());
        ("python3".to_string(), args, true)
    } else {
        (argv[0].clone(), argv[1..].to_vec(), false)
    };

    let mut effective_env = env.clone();
    let (exec_program, exec_args) = if let Some(wrap_fn) = wrapper {
        let mut full_argv = Vec::with_capacity(1 + base_args.len());
        full_argv.push(base_program);
        full_argv.extend(base_args);
        match wrap_fn(&full_argv) {
            Ok(wrapped) => {
                for (k, v) in wrapped.env_overrides {
                    effective_env.insert(k, v);
                }
                (wrapped.program.to_string_lossy().into_owned(), wrapped.args)
            }
            Err(err) => {
                let log_file = open_log_file(log_path)?;
                let _ = writeln!(&log_file, "failed to wrap check command: {err}");
                return Ok(CheckOutcome {
                    kind,
                    argv: argv.to_vec(),
                    exit_code: None,
                    duration_ms: 0,
                    log_path: log_path.to_path_buf(),
                    timed_out: false,
                    log_cap_exceeded: false,
                    summary: Some(format!("failed to wrap check command: {err}")),
                    error: Some(err),
                    wrap_failed: true,
                });
            }
        }
    } else {
        (base_program, base_args)
    };

    let log_file = open_log_file(log_path)?;
    let log_exceeded = Arc::new(AtomicBool::new(false));
    let log_state = Arc::new(Mutex::new(LogState {
        file: log_file,
        bytes_written: 0,
        exceeded: Arc::clone(&log_exceeded),
    }));

    let start = Instant::now();
    let mut command = Command::new(&exec_program);
    command
        .args(&exec_args)
        .current_dir(worktree)
        .env_clear()
        .envs(&effective_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let spawn_res = command.spawn();

    let mut child = match spawn_res {
        Ok(c) => c,
        Err(err) => {
            if let Ok(mut state) = log_state.lock() {
                let _ = writeln!(state.file, "failed to spawn {exec_program}: {err}");
            }
            return Ok(CheckOutcome {
                kind,
                argv: argv.to_vec(),
                exit_code: None,
                duration_ms: start.elapsed().as_millis() as u64,
                log_path: log_path.to_path_buf(),
                timed_out: false,
                log_cap_exceeded: false,
                summary: Some(format!("failed to spawn {exec_program}: {err}")),
                error: Some(err.to_string()),
                wrap_failed: false,
            });
        }
    };

    let stdout_thread = child
        .stdout
        .take()
        .map(|pipe| spawn_log_pump(pipe, Arc::clone(&log_state)));
    let stderr_thread = child
        .stderr
        .take()
        .map(|pipe| spawn_log_pump(pipe, log_state));

    let mut timed_out = false;
    let mut exit_code = None;

    loop {
        if log_exceeded.load(Ordering::Acquire) {
            kill_process_tree(&mut child);
            let _ = child.wait();
            break;
        }
        if let Some(status) = child.try_wait()? {
            exit_code = status.code();
            break;
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            kill_process_tree(&mut child);
            let _ = child.wait();
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    let cap_hit = log_exceeded.load(Ordering::Acquire);
    // On macOS a setsid() grandchild can hold stdout/stderr open past killpg; do not
    // block the delivery loop forever waiting for those pump threads after timeout/cap.
    if timed_out || cap_hit {
        thread::sleep(Duration::from_millis(100));
    } else {
        join_io_thread(stdout_thread);
        join_io_thread(stderr_thread);
    }

    let passed = exit_code == Some(0) && !timed_out && !cap_hit;
    let summary = if used_wrapper || !passed {
        read_summary_tail(log_path)
    } else {
        None
    };

    Ok(CheckOutcome {
        kind,
        argv: argv.to_vec(),
        exit_code,
        duration_ms: start.elapsed().as_millis() as u64,
        log_path: log_path.to_path_buf(),
        timed_out,
        log_cap_exceeded: cap_hit,
        summary,
        error: None,
        wrap_failed: false,
    })
}

fn kill_process_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;
        let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
    }
    let _ = child.kill();
}

fn join_io_thread(handle: Option<JoinHandle<()>>) {
    if let Some(h) = handle {
        let _ = h.join();
    }
}

fn spawn_log_pump<R: Read + Send + 'static>(
    mut reader: R,
    log_state: Arc<Mutex<LogState>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let Ok(mut state) = log_state.lock() else {
                        break;
                    };
                    if state.exceeded.load(Ordering::Acquire) {
                        break;
                    }
                    let remaining = MAX_CHECK_LOG_BYTES.saturating_sub(state.bytes_written);
                    if n <= remaining {
                        if state.file.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        state.bytes_written += n;
                    } else {
                        if remaining > 0 {
                            let _ = state.file.write_all(&buf[..remaining]);
                            state.bytes_written += remaining;
                        }
                        state.exceeded.store(true, Ordering::Release);
                        break;
                    }
                }
            }
        }
    })
}

fn read_summary_tail(log_path: &Path) -> Option<String> {
    let bytes = fs::read(log_path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let slice = if bytes.len() > SUMMARY_TAIL_BYTES {
        &bytes[bytes.len() - SUMMARY_TAIL_BYTES..]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

pub(crate) fn next_phase_via_specs_py(workspace: &Path) -> Option<String> {
    let script = workspace.join(".agents/skills/spec-planner/scripts/specs.py");
    if !script.is_file() || crate::factory::events::reject_if_symlink(&script).is_err() {
        return None;
    }
    let output = Command::new("python3")
        .arg(&script)
        .arg("--root")
        .arg(workspace)
        .arg("next-phase")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    #[derive(Deserialize)]
    struct NextPhaseOut {
        next: String,
    }
    let parsed: NextPhaseOut = serde_json::from_slice(&output.stdout).ok()?;
    let trimmed = parsed.next.trim();
    if trimmed.len() == 3 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

const SCRIPT_TIMEOUT: Duration = Duration::from_secs(60);
const SCRIPT_OUTPUT_BYTES: usize = 1024 * 1024;

/// Runs one of the workspace's skill scripts with a fixed argv, no
/// shell and a time limit, and returns what it printed on stdout.
fn run_workspace_script(workspace: &Path, script: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let name = Path::new(script)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = workspace.join(script);
    if !path.is_file() || crate::factory::events::reject_if_symlink(&path).is_err() {
        return Err(format!("{name} is not in this workspace"));
    }
    let mut child = Command::new("python3")
        .arg(&path)
        .arg("--root")
        .arg(workspace)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name} could not start: {e}"))?;
    match super::wait_child_with_timeout_and_drain(&mut child, SCRIPT_TIMEOUT, SCRIPT_OUTPUT_BYTES)
    {
        Ok(super::ChildWaitOutcome::Exited { stdout, .. }) => Ok(stdout),
        Ok(super::ChildWaitOutcome::TimedOut) => Err(format!("{name} did not finish in time")),
        Err(e) => Err(format!("{name} failed: {e}")),
    }
}

/// What `specs.py new-task` made: the task's code and file, relative to the
/// workspace, and the delivery task's new code when it was moved down to stay last.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NewSpecTask {
    pub task: String,
    pub file: String,
    #[serde(default)]
    pub delivery: Option<String>,
}

/// Runs `specs.py new-task <phase> --title <title> --type "Bug Fix"` in
/// `workspace`. The phase must match the phase pattern and the title must be one
/// short line before either reaches the argv.
pub fn new_task_via_specs_py(
    workspace: &Path,
    phase: &str,
    title: &str,
) -> Result<NewSpecTask, String> {
    if !numbered_id(phase, "p-") {
        return Err(format!("{phase:?} is not a phase id"));
    }
    if title.trim().is_empty()
        || title.starts_with('-')
        || title.chars().count() > 200
        || title.chars().any(char::is_control)
    {
        return Err("the task title must be one line of at most 200 characters".into());
    }
    let stdout = run_workspace_script(
        workspace,
        ".agents/skills/spec-planner/scripts/specs.py",
        &["new-task", phase, "--title", title, "--type", "Bug Fix"],
    )?;
    let value: serde_json::Value = serde_json::from_slice(&stdout)
        .map_err(|_| "specs.py did not answer in JSON".to_string())?;
    if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
        return Err(format!("specs.py: {error}"));
    }
    serde_json::from_value(value).map_err(|_| "specs.py did not name the new task".to_string())
}

/// Runs `specs.py lint <phase>` in `workspace`. The problems it reports, or why it
/// could not run: a plan that was not linted is never treated as passing.
pub fn lint_via_specs_py(workspace: &Path, phase: &str) -> Result<(), Vec<String>> {
    let stdout = run_workspace_script(
        workspace,
        ".agents/skills/spec-planner/scripts/specs.py",
        &["lint", phase],
    )
    .map_err(|e| vec![format!("the plan could not be linted: {e}")])?;
    #[derive(Deserialize)]
    struct LintOut {
        ok: Option<bool>,
        #[serde(default)]
        problems: Vec<serde_json::Value>,
        error: Option<String>,
    }
    let parsed: LintOut = serde_json::from_slice(&stdout)
        .map_err(|_| vec!["specs.py lint did not answer in JSON".to_string()])?;
    if let Some(error) = parsed.error {
        return Err(vec![error]);
    }
    if parsed.ok == Some(true) {
        return Ok(());
    }
    let problems: Vec<String> = parsed
        .problems
        .iter()
        .map(|p| {
            p.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| p.to_string())
        })
        .take(50)
        .collect();
    Err(if problems.is_empty() {
        vec!["specs.py lint did not pass".into()]
    } else {
        problems
    })
}

/// A change to `sprints/` that `/build` makes for a plan no open sprint holds.
#[derive(Debug, Clone, PartialEq)]
pub enum SprintChange {
    /// A new open sprint with the one phase.
    Create { phase: String, effort: f64 },
    /// The phase added to the open sprint.
    AddPhase {
        sprint: String,
        phase: String,
        effort: f64,
    },
}

fn numbered_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|rest| {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let tail = &rest[digits..];
        digits >= 3
            && id.len() <= 96
            && tail.len() > 1
            && tail.starts_with('-')
            && !tail.ends_with('-')
            && tail[1..]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// Runs `sprints.py create` or `add-phase` for `change` and returns its JSON. The
/// ids must match the phase and sprint patterns before they reach the argv.
pub fn sprint_via_sprints_py(
    workspace: &Path,
    change: &SprintChange,
) -> Result<serde_json::Value, String> {
    let (phase, effort) = match change {
        SprintChange::Create { phase, effort } | SprintChange::AddPhase { phase, effort, .. } => {
            (phase, *effort)
        }
    };
    if !numbered_id(phase, "p-") {
        return Err(format!("{phase:?} is not a phase id"));
    }
    if !(effort.is_finite() && effort > 0.0 && effort <= 100.0) {
        return Err("the effort must be between 0 and 100 days".into());
    }
    let effort = format!("{effort:.1}");
    let mut args: Vec<&str> = Vec::new();
    match change {
        SprintChange::Create { .. } => {
            args.extend([
                "create", "--title", phase, "--slug", phase, "--phase", phase,
            ]);
        }
        SprintChange::AddPhase { sprint, .. } => {
            if !numbered_id(sprint, "s-") {
                return Err(format!("{sprint:?} is not a sprint id"));
            }
            args.extend(["add-phase", sprint, phase]);
        }
    }
    args.extend(["--moscow", "Must Have", "--effort", &effort]);
    let stdout = run_workspace_script(
        workspace,
        ".agents/skills/pm-new-sprint/scripts/sprints.py",
        &args,
    )?;
    let value: serde_json::Value = serde_json::from_slice(&stdout)
        .map_err(|_| "sprints.py did not answer in JSON".to_string())?;
    if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
        return Err(format!("sprints.py: {error}"));
    }
    Ok(value)
}
