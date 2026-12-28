//! Records what a run used: one `token_ledger` row per model, and the run's
//! `worker_run` row.

use crate::foundry::store::FoundryDb;
use crate::foundry::store::FoundryDbError;
use crate::foundry::store::models::{RunnerType, TokenLedgerRecord, WorkerRunRecord};
use crate::foundry::store::repo::Repo;

use super::prices::{
    CostEstimate, PriceEntry, TokenBreakdown, builtin_gemini_prices, estimate_gemini_cost,
};
use super::{AgentRunRequest, RunEnd, RunnerEvent, STARTED};

/// Returns the display cost for a model row, distinguishing exact Claude totals,
/// estimated Gemini API costs, Google-plan `agy` runs, and unknown prices.
pub fn classify_cost(model: &str, route: &str, date: &str, row: &ModelTokens) -> CostEstimate {
    classify_cost_with_overrides(model, route, date, row, &[])
}

pub fn classify_cost_with_overrides(
    model: &str,
    route: &str,
    date: &str,
    row: &ModelTokens,
    overrides: &[PriceEntry],
) -> CostEstimate {
    if route == "agy" {
        return CostEstimate::PlanCovered;
    }
    if model.starts_with("gemini-") {
        if row.cost_usd.is_finite() && row.cost_usd > 0.0 {
            return CostEstimate::Estimated {
                cost_usd: row.cost_usd,
                checked_on: row
                    .price_checked_on
                    .clone()
                    .unwrap_or_else(|| date.to_string()),
            };
        }
        let builtin = builtin_gemini_prices();
        return estimate_gemini_cost(
            model,
            date,
            TokenBreakdown {
                input_tokens: row.input,
                cached_input_tokens: row.cache_read,
                cache_write_tokens: row.cache_write,
                output_tokens: row.output,
                thinking_tokens: 0,
            },
            &builtin,
            overrides,
        );
    }
    CostEstimate::Reported {
        cost_usd: if row.cost_usd.is_finite() {
            row.cost_usd.max(0.0)
        } else {
            0.0
        },
    }
}

/// Fills `route`, `cost_source`, `price_checked_on`, and estimated `cost_usd` for each row.
pub fn price_rows(rows: &mut [ModelTokens], route: &str, date: &str, overrides: &[PriceEntry]) {
    let builtin = builtin_gemini_prices();
    for row in rows {
        row.route = Some(route.to_string());
        match route {
            "agy" => {
                row.cost_usd = 0.0;
                row.cost_source = Some("plan".to_string());
                row.price_checked_on = None;
            }
            "sdk" => {
                let est = estimate_gemini_cost(
                    &row.model,
                    date,
                    TokenBreakdown {
                        input_tokens: row.input,
                        cached_input_tokens: row.cache_read,
                        cache_write_tokens: row.cache_write,
                        output_tokens: row.output,
                        thinking_tokens: 0,
                    },
                    &builtin,
                    overrides,
                );
                match est {
                    CostEstimate::Estimated {
                        cost_usd,
                        checked_on,
                    } => {
                        row.cost_usd = cost_usd;
                        row.cost_source = Some("estimated".to_string());
                        row.price_checked_on = Some(checked_on);
                    }
                    _ => {
                        row.cost_usd = 0.0;
                        row.cost_source = Some("unknown".to_string());
                        row.price_checked_on = None;
                    }
                }
            }
            _ => {
                row.cost_source = Some("reported".to_string());
                row.price_checked_on = None;
            }
        }
    }
}

/// What one model used during a run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelTokens {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
    pub route: Option<String>,
    pub cost_source: Option<String>,
    pub price_checked_on: Option<String>,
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
            route: row.route.clone(),
            cost_source: row.cost_source.clone(),
            price_checked_on: row.price_checked_on.clone(),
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
    let route = rows.iter().find_map(|r| r.route.clone());
    let cost_source = if rows
        .iter()
        .any(|r| r.cost_source.as_deref() == Some("unknown"))
    {
        Some("unknown".to_string())
    } else {
        rows.iter().find_map(|r| r.cost_source.clone())
    };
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
        route,
        cost_source,
    })
    .await
}
