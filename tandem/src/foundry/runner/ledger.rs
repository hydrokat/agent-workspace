//! Records what a run used: one `token_ledger` row per model, and the run's
//! `worker_run` row.

use crate::foundry::store::FoundryDb;
use crate::foundry::store::FoundryDbError;
use crate::foundry::store::models::{RunnerType, TokenLedgerRecord, WorkerRunRecord};
use crate::foundry::store::repo::Repo;

use super::{AgentRunRequest, RunEnd, RunnerEvent, STARTED};

/// What one model used during a run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelTokens {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
}

impl ModelTokens {
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

/// The usage event for a run's per-model totals, so the event and the ledger agree.
pub fn usage_event(rows: &[ModelTokens]) -> RunnerEvent {
    let sum = |f: fn(&ModelTokens) -> u64| rows.iter().map(f).fold(0u64, u64::saturating_add);
    RunnerEvent::Usage {
        input_tokens: sum(|r| r.input),
        output_tokens: sum(|r| r.output),
        cache_tokens: sum(|r| r.cache_read.saturating_add(r.cache_write)),
        cost_usd: rows.iter().map(|r| r.cost_usd).sum(),
    }
}

pub async fn write_ledger<D: FoundryDb>(
    repo: &Repo<D>,
    req: &AgentRunRequest,
    rows: &[ModelTokens],
) -> Result<(), FoundryDbError> {
    let at = repo.now();
    for (index, row) in rows.iter().enumerate() {
        repo.put(TokenLedgerRecord {
            id: format!("{}-{index}", req.run_id),
            run: Some(req.run_id.clone()),
            task: req.task.clone(),
            sprint: req.sprint.clone(),
            slot: req.slot,
            model: row.model.clone(),
            input_tokens: row.input,
            output_tokens: row.output,
            cache_read_tokens: row.cache_read,
            cache_write_tokens: row.cache_write,
            cost_usd: if row.cost_usd.is_finite() {
                row.cost_usd.max(0.0)
            } else {
                0.0
            },
            at,
        })
        .await?;
    }
    Ok(())
}

/// Writes the run's `worker_run` row: `end` is `None` while the run is going.
pub async fn write_run<D: FoundryDb>(
    repo: &Repo<D>,
    req: &AgentRunRequest,
    end: Option<&RunEnd>,
    rows: &[ModelTokens],
    log_path: Option<String>,
) -> Result<(), FoundryDbError> {
    let cost: f64 = rows
        .iter()
        .map(|r| r.cost_usd)
        .filter(|c| c.is_finite())
        .sum();
    repo.put(WorkerRunRecord {
        id: req.run_id.clone(),
        task: req.task.clone().unwrap_or_default(),
        sprint: req.sprint.clone(),
        runner_type: RunnerType::LocalWorktree,
        external_run_id: end.and_then(|e| e.session_id.clone()),
        status: end.map_or(STARTED, |e| e.status.as_str()).to_string(),
        tokens_used: rows
            .iter()
            .map(ModelTokens::total)
            .fold(0u64, u64::saturating_add),
        cost_usd: cost.max(0.0),
        log_path,
        failure_kind: end.and_then(|e| e.failure.clone()),
    })
    .await
}
