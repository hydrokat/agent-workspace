//! Dated token-price estimation for Gemini API-key runs.
//!
//! Only Claude Code reports exact USD cost. Gemini API-key runs report token counts
//! only, so estimates come from dated per-million-token entries (never invented as 0
//! when a model has no configured price). Users may override entries in
//! `.factory/config.toml` without a release.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_PRICE_PER_MTOK: f64 = 10_000.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceEntry {
    pub model_prefix: String,
    pub effective_from: String,
    pub checked_on: String,
    pub input_per_mtok: f64,
    pub cached_input_per_mtok: f64,
    #[serde(default)]
    pub cache_write_per_mtok: Option<f64>,
    pub output_per_mtok: f64,
    #[serde(default)]
    pub long_prompt_threshold: Option<u64>,
    #[serde(default)]
    pub long_input_per_mtok: Option<f64>,
    #[serde(default)]
    pub long_output_per_mtok: Option<f64>,
}

impl PriceEntry {
    pub fn validate(&self) -> Result<(), String> {
        if self.model_prefix.trim().is_empty() {
            return Err("price model_prefix must not be empty".into());
        }
        if !valid_iso_date(&self.effective_from) || !valid_iso_date(&self.checked_on) {
            return Err("price dates must use YYYY-MM-DD".into());
        }
        for (name, val) in [
            ("input_per_mtok", self.input_per_mtok),
            ("cached_input_per_mtok", self.cached_input_per_mtok),
            ("output_per_mtok", self.output_per_mtok),
        ] {
            check_rate(name, val)?;
        }
        if let Some(v) = self.cache_write_per_mtok {
            check_rate("cache_write_per_mtok", v)?;
        }
        if let Some(v) = self.long_input_per_mtok {
            check_rate("long_input_per_mtok", v)?;
        }
        if let Some(v) = self.long_output_per_mtok {
            check_rate("long_output_per_mtok", v)?;
        }
        Ok(())
    }
}

fn check_rate(name: &str, value: f64) -> Result<(), String> {
    if !value.is_finite() || !(0.0..=MAX_PRICE_PER_MTOK).contains(&value) {
        return Err(format!(
            "{name} must be a finite number between 0 and {MAX_PRICE_PER_MTOK}"
        ));
    }
    Ok(())
}

fn valid_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let Ok(year) = s[0..4].parse::<u32>() else {
        return false;
    };
    let Ok(month) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = s[8..10].parse::<u32>() else {
        return false;
    };
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=max_day).contains(&day)
}

/// Returns today's UTC date as `YYYY-MM-DD`.
pub fn today_iso_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    iso_date_from_unix_days((secs / 86_400) as i64)
}

fn iso_date_from_unix_days(days: i64) -> String {
    // Howard Hinnant's civil-from-days conversion avoids pulling in a date crate.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[derive(Debug, Clone, PartialEq)]
pub enum CostEstimate {
    Reported { cost_usd: f64 },
    Estimated { cost_usd: f64, checked_on: String },
    PlanCovered,
    Unknown,
}

impl CostEstimate {
    pub fn display(&self) -> String {
        match self {
            Self::Reported { cost_usd } => format!("${cost_usd:.2}"),
            Self::Estimated { cost_usd, .. } => format!("~${cost_usd:.2} (estimate)"),
            Self::PlanCovered => "Google plan".to_string(),
            Self::Unknown => "cost unknown".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenBreakdown {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
}

/// Selects the latest valid price entry matching `model` effective on or before `date`.
/// User overrides take precedence over built-in entries for the same model and date.
pub fn select_price<'a>(
    model: &str,
    date: &str,
    builtin: &'a [PriceEntry],
    overrides: &'a [PriceEntry],
) -> Option<&'a PriceEntry> {
    let pick = |list: &'a [PriceEntry]| -> Option<&'a PriceEntry> {
        list.iter()
            .filter(|e| {
                e.validate().is_ok()
                    && model.starts_with(&e.model_prefix)
                    && e.effective_from.as_str() <= date
            })
            .max_by(|a, b| {
                a.model_prefix
                    .len()
                    .cmp(&b.model_prefix.len())
                    .then_with(|| a.effective_from.cmp(&b.effective_from))
            })
    };
    pick(overrides).or_else(|| pick(builtin))
}

pub fn estimate_gemini_cost(
    model: &str,
    date: &str,
    tokens: TokenBreakdown,
    builtin: &[PriceEntry],
    overrides: &[PriceEntry],
) -> CostEstimate {
    let Some(entry) = select_price(model, date, builtin, overrides) else {
        return CostEstimate::Unknown;
    };
    let total_input = tokens
        .input_tokens
        .saturating_add(tokens.cached_input_tokens)
        .saturating_add(tokens.cache_write_tokens);
    let long = entry
        .long_prompt_threshold
        .is_some_and(|threshold| total_input > threshold);
    let in_rate = if long {
        entry.long_input_per_mtok.unwrap_or(entry.input_per_mtok)
    } else {
        entry.input_per_mtok
    };
    let out_rate = if long {
        entry.long_output_per_mtok.unwrap_or(entry.output_per_mtok)
    } else {
        entry.output_per_mtok
    };
    let write_rate = entry.cache_write_per_mtok.unwrap_or(in_rate);
    let billed_output = tokens.output_tokens.saturating_add(tokens.thinking_tokens);
    let cost = (tokens.input_tokens as f64 / 1_000_000.0) * in_rate
        + (tokens.cached_input_tokens as f64 / 1_000_000.0) * entry.cached_input_per_mtok
        + (tokens.cache_write_tokens as f64 / 1_000_000.0) * write_rate
        + (billed_output as f64 / 1_000_000.0) * out_rate;
    if !cost.is_finite() || cost < 0.0 {
        return CostEstimate::Unknown;
    }
    CostEstimate::Estimated {
        cost_usd: cost,
        checked_on: entry.checked_on.clone(),
    }
}

/// Dated Gemini API rates checked against Google AI Studio / Vertex AI docs on 2026-12-28.
/// Global base rates in USD per 1M tokens. Gemini 4 cache writes move to 1.25x base input
/// on 2027-01-12; `gemini-3.8-flash` moves from introductory to standard rate on 2027-01-01.
pub fn builtin_gemini_prices() -> Vec<PriceEntry> {
    let checked = "2026-12-28";
    vec![
        PriceEntry {
            model_prefix: "gemini-4-carbon".into(),
            effective_from: "2026-01-01".into(),
            checked_on: checked.into(),
            input_per_mtok: 4.00,
            cached_input_per_mtok: 0.20,
            cache_write_per_mtok: None,
            output_per_mtok: 20.00,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-4-carbon".into(),
            effective_from: "2027-01-12".into(),
            checked_on: checked.into(),
            input_per_mtok: 4.00,
            cached_input_per_mtok: 0.20,
            cache_write_per_mtok: Some(5.00),
            output_per_mtok: 20.00,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-4-neon".into(),
            effective_from: "2026-01-01".into(),
            checked_on: checked.into(),
            input_per_mtok: 3.00,
            cached_input_per_mtok: 0.15,
            cache_write_per_mtok: None,
            output_per_mtok: 15.00,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-4-neon".into(),
            effective_from: "2027-01-12".into(),
            checked_on: checked.into(),
            input_per_mtok: 3.00,
            cached_input_per_mtok: 0.15,
            cache_write_per_mtok: Some(3.75),
            output_per_mtok: 15.00,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-4-hydrogen".into(),
            effective_from: "2026-01-01".into(),
            checked_on: checked.into(),
            input_per_mtok: 1.50,
            cached_input_per_mtok: 0.075,
            cache_write_per_mtok: None,
            output_per_mtok: 7.50,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-4-hydrogen".into(),
            effective_from: "2027-01-12".into(),
            checked_on: checked.into(),
            input_per_mtok: 1.50,
            cached_input_per_mtok: 0.075,
            cache_write_per_mtok: Some(1.875),
            output_per_mtok: 7.50,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-helium".into(),
            effective_from: "2026-01-01".into(),
            checked_on: checked.into(),
            input_per_mtok: 1.50,
            cached_input_per_mtok: 0.075,
            cache_write_per_mtok: None,
            output_per_mtok: 7.50,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-helium".into(),
            effective_from: "2027-01-12".into(),
            checked_on: checked.into(),
            input_per_mtok: 1.50,
            cached_input_per_mtok: 0.075,
            cache_write_per_mtok: Some(1.875),
            output_per_mtok: 7.50,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-3.8-flash".into(),
            effective_from: "2026-01-01".into(),
            checked_on: checked.into(),
            input_per_mtok: 0.75,
            cached_input_per_mtok: 0.0375,
            cache_write_per_mtok: None,
            output_per_mtok: 3.75,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
        PriceEntry {
            model_prefix: "gemini-3.8-flash".into(),
            effective_from: "2027-01-01".into(),
            checked_on: checked.into(),
            input_per_mtok: 1.50,
            cached_input_per_mtok: 0.075,
            cache_write_per_mtok: None,
            output_per_mtok: 7.50,
            long_prompt_threshold: None,
            long_input_per_mtok: None,
            long_output_per_mtok: None,
        },
    ]
}
