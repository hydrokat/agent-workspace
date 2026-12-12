//! Bounded, argv-only execution of the VCS command line tools.
//!
//! A run never goes through a shell, has no stdin, is killed at the timeout and
//! keeps at most `max_bytes` of stdout and 64 KiB of stderr.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const CLI_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliRun {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("cli not found")]
    NotFound,
    #[error("cli timed out")]
    Timeout,
    #[error("cli output too large")]
    TooLarge,
    #[error("cli could not be run")]
    Io,
}

pub type CliRunner = Arc<dyn Fn(&Path, &[String]) -> Result<CliRun, RunError> + Send + Sync>;

pub fn command_runner(bin: PathBuf, timeout: Duration, max_bytes: usize) -> CliRunner {
    Arc::new(move |cwd, args| run_command(&bin, cwd, args, timeout, max_bytes))
}

fn read_capped<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
    overflow: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() + n > cap {
                        buf.extend_from_slice(&chunk[..cap.saturating_sub(buf.len())]);
                        overflow.store(true, Ordering::SeqCst);
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
        }
        buf
    })
}

fn run_command(
    bin: &Path,
    cwd: &Path,
    args: &[String],
    timeout: Duration,
    max_bytes: usize,
) -> Result<CliRun, RunError> {
    let mut child = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => RunError::NotFound,
            _ => RunError::Io,
        })?;

    let stdout = child.stdout.take().ok_or(RunError::Io)?;
    let stderr = child.stderr.take().ok_or(RunError::Io)?;
    let out_overflow = Arc::new(AtomicBool::new(false));
    let err_overflow = Arc::new(AtomicBool::new(false));
    let out_reader = read_capped(stdout, max_bytes, out_overflow.clone());
    let err_reader = read_capped(stderr, MAX_STDERR_BYTES, err_overflow);

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if out_overflow.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::TooLarge);
                }
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(RunError::Io),
        }
    };

    // A grandchild can keep the pipes open after the child exits.
    while !(out_reader.is_finished() && err_reader.is_finished()) {
        if started.elapsed() >= timeout {
            return Err(RunError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let out_bytes = out_reader.join().map_err(|_| RunError::Io)?;
    let err_bytes = err_reader.join().map_err(|_| RunError::Io)?;
    if out_overflow.load(Ordering::SeqCst) {
        return Err(RunError::TooLarge);
    }
    Ok(CliRun {
        code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
    })
}
