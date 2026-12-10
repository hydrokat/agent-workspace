use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::factory::broker::result::{JobResult, parse_and_validate_result_strict};
use crate::factory::events::reject_if_symlink;
use crate::tmux::client::TmuxClient;
use crate::tmux::tabs::parse_panes;

use super::{LaunchedWorker, WorkerError, WorkerWatchOutcome};

pub const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_millis(200);
const MAX_CONSECUTIVE_POLL_ERRORS: u8 = 3;
const SDK_SETTLE: Duration = Duration::from_secs(10);

pub(crate) fn read_pane_id_file(job_dir: &Path) -> Option<String> {
    let pane_path = job_dir.join("pane_id");
    if reject_if_symlink(&pane_path).is_err() || !pane_path.is_file() {
        return None;
    }
    let raw = fs::read_to_string(pane_path).ok()?;
    let trimmed = raw.trim();
    if trimmed.starts_with('%')
        && trimmed.len() > 1
        && trimmed[1..].bytes().all(|b| b.is_ascii_digit())
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn is_pane_alive(tmux: &TmuxClient, pane_id: &str) -> Result<bool, WorkerError> {
    let args = ["list-panes", "-a", "-F", crate::tmux::tabs::FORMAT];
    let res = tmux.run(&args)?;
    if res.code != 0 {
        return Err(WorkerError::Invalid(format!(
            "tmux list-panes exited {}: {}",
            res.code,
            res.out.trim()
        )));
    }
    let panes = parse_panes(&res.out);
    Ok(panes.iter().any(|p| p.id == pane_id && !p.dead))
}

/// Lets an SDK agent host record its final usage after the worker wrote `result.json`.
fn settle_sdk_host(tmux: &TmuxClient, worker: &LaunchedWorker, pane_id: &str, interval: Duration) {
    if super::job_runtime(&worker.job_dir) != super::RUNTIME_SDK {
        return;
    }
    let until = Instant::now() + SDK_SETTLE;
    while Instant::now() < until {
        if crate::factory::sdk::status::read_status(&worker.job_dir)
            .is_some_and(|s| s.state.is_terminal())
            || matches!(is_pane_alive(tmux, pane_id), Ok(false) | Err(_))
        {
            return;
        }
        std::thread::sleep(interval.min(Duration::from_millis(100)));
    }
}

fn read_relaunched_pane_id(worker: &LaunchedWorker, current: &str) -> Option<String> {
    read_pane_id_file(&worker.job_dir).filter(|id| id != current)
}

fn check_valid_result(worker: &LaunchedWorker) -> Option<JobResult> {
    if !worker.result_path.is_file() {
        return None;
    }
    parse_and_validate_result_strict(&worker.result_path, worker.attempt > 1).ok()
}

pub fn watch_with_interval(
    tmux: &TmuxClient,
    worker: &LaunchedWorker,
    stop_requested: &dyn Fn() -> bool,
    interval: Duration,
) -> Result<WorkerWatchOutcome, WorkerError> {
    let deadline = Instant::now() + Duration::from_secs(worker.time_limit_secs);
    let mut active_pane_id = worker.pane_id.clone();
    let mut poll_errors: u8 = 0;

    loop {
        if stop_requested() {
            let _ = tmux.kill_pane(&active_pane_id);
            return Ok(WorkerWatchOutcome::Interrupted);
        }

        if let Some(result) = check_valid_result(worker) {
            settle_sdk_host(tmux, worker, &active_pane_id, interval);
            return Ok(WorkerWatchOutcome::Completed(result));
        }

        if let Some(next_pane) = read_relaunched_pane_id(worker, &active_pane_id) {
            active_pane_id = next_pane;
            poll_errors = 0;
        }

        match is_pane_alive(tmux, &active_pane_id) {
            Ok(true) => {
                poll_errors = 0;
                if let Some(status) = crate::factory::sdk::status::read_status(&worker.job_dir)
                    && status.is_stale(crate::factory::store::current_time())
                {
                    let _ = tmux.kill_pane(&active_pane_id);
                    return Ok(WorkerWatchOutcome::ExitedWithoutResult {
                        detail: format!(
                            "agent host stopped responding (last heartbeat {:.0}s ago)",
                            crate::factory::store::current_time() - status.updated_at
                        ),
                    });
                }
            }
            Ok(false) => {
                if let Some(next_pane) = read_relaunched_pane_id(worker, &active_pane_id) {
                    active_pane_id = next_pane;
                    poll_errors = 0;
                    continue;
                }
                if let Some(result) = check_valid_result(worker) {
                    return Ok(WorkerWatchOutcome::Completed(result));
                }
                let host_error = crate::factory::sdk::status::read_status(&worker.job_dir)
                    .and_then(|s| {
                        s.error
                            .map(|e| format!("agent host {}: {e}", s.state.label()))
                    });
                let detail = if let Some(err) = host_error.filter(|_| !worker.result_path.exists())
                {
                    err
                } else if !worker.result_path.exists() {
                    format!(
                        "worker pane {} exited without writing result.json",
                        active_pane_id
                    )
                } else {
                    match parse_and_validate_result_strict(&worker.result_path, worker.attempt > 1)
                    {
                        Ok(result) => return Ok(WorkerWatchOutcome::Completed(result)),
                        Err(err) => err.to_string(),
                    }
                };
                return Ok(WorkerWatchOutcome::ExitedWithoutResult { detail });
            }
            Err(err) => {
                poll_errors = poll_errors.saturating_add(1);
                if poll_errors >= MAX_CONSECUTIVE_POLL_ERRORS {
                    return Err(err);
                }
            }
        }

        if Instant::now() >= deadline {
            let _ = tmux.kill_pane(&active_pane_id);
            return Ok(WorkerWatchOutcome::TimedOut {
                limit_secs: worker.time_limit_secs,
            });
        }

        std::thread::sleep(interval);
    }
}
