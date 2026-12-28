//! Tests for dated Gemini cost estimation, config overrides, route labeling,
//! legacy record decoding, and dashboard footer formatting.

use serde_json::json;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::runner::ledger::{ModelTokens, classify_cost, price_rows};
use tandem::foundry::runner::prices::{
    CostEstimate, PriceEntry, TokenBreakdown, builtin_gemini_prices, estimate_gemini_cost,
    today_iso_date,
};
use tandem::foundry::store::models::{RunnerType, TokenLedgerRecord, WorkerRunRecord};
use tandem::foundry::tui::app::Snapshot;
use tandem::foundry::tui::footer::{BudgetConfig, footer_lines};

fn entry(prefix: &str, from: &str, in_rate: f64, cache_rate: f64, out_rate: f64) -> PriceEntry {
    PriceEntry {
        model_prefix: prefix.into(),
        effective_from: from.into(),
        checked_on: "2026-12-28".into(),
        input_per_mtok: in_rate,
        cached_input_per_mtok: cache_rate,
        cache_write_per_mtok: None,
        output_per_mtok: out_rate,
        long_prompt_threshold: Some(200_000),
        long_input_per_mtok: Some(in_rate * 2.0),
        long_output_per_mtok: Some(out_rate * 1.5),
    }
}

fn run_row(
    id: &str,
    sprint: &str,
    tokens: u64,
    cost: f64,
    route: Option<&str>,
    cost_source: Option<&str>,
) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        task: "t-1".into(),
        sprint: Some(sprint.into()),
        runner_type: RunnerType::LocalWorktree,
        external_run_id: None,
        status: "SUCCESS".into(),
        tokens_used: tokens,
        cost_usd: cost,
        log_path: None,
        failure_kind: None,
        route: route.map(String::from),
        cost_source: cost_source.map(String::from),
    }
}

#[test]
fn picks_effective_price_by_date_handles_long_prompt_thinking_and_cache_writes() {
    let builtin = builtin_gemini_prices();
    let flash_tokens = TokenBreakdown {
        input_tokens: 1_000_000,
        cached_input_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        thinking_tokens: 0,
    };
    assert_eq!(
        estimate_gemini_cost(
            "gemini-3.8-flash",
            "2026-12-31",
            flash_tokens,
            &builtin,
            &[]
        )
        .display(),
        "~$0.75 (estimate)"
    );
    assert_eq!(
        estimate_gemini_cost(
            "gemini-3.8-flash",
            "2027-01-01",
            flash_tokens,
            &builtin,
            &[]
        )
        .display(),
        "~$1.50 (estimate)"
    );

    let write_tokens = TokenBreakdown {
        input_tokens: 0,
        cached_input_tokens: 0,
        cache_write_tokens: 1_000_000,
        output_tokens: 0,
        thinking_tokens: 0,
    };
    assert_eq!(
        estimate_gemini_cost("gemini-4-carbon", "2027-01-11", write_tokens, &builtin, &[])
            .display(),
        "~$4.00 (estimate)"
    );
    assert_eq!(
        estimate_gemini_cost("gemini-4-carbon", "2027-01-12", write_tokens, &builtin, &[])
            .display(),
        "~$5.00 (estimate)"
    );

    let table = vec![
        entry("gemini-4", "2026-06-01", 1.0, 0.25, 4.0),
        entry("gemini-4", "2027-01-01", 2.0, 0.5, 8.0),
    ];
    let short = TokenBreakdown {
        input_tokens: 100_000,
        cached_input_tokens: 50_000,
        cache_write_tokens: 0,
        output_tokens: 25_000,
        thinking_tokens: 25_000,
    };
    assert_eq!(
        estimate_gemini_cost("gemini-4-neon", "2026-12-31", short, &table, &[]).display(),
        "~$0.31 (estimate)"
    );
    assert_eq!(
        estimate_gemini_cost("gemini-4-neon", "2027-01-01", short, &table, &[]).display(),
        "~$0.62 (estimate)"
    );

    let long = TokenBreakdown {
        input_tokens: 250_000,
        cached_input_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 100_000,
        thinking_tokens: 0,
    };
    assert_eq!(
        estimate_gemini_cost("gemini-4-neon", "2026-12-31", long, &table, &[]).display(),
        "~$1.10 (estimate)"
    );
    assert_eq!(today_iso_date().len(), 10);
}

#[test]
fn config_overrides_win_and_invalid_prices_are_rejected() {
    let toml_text = r#"
[[gemini_prices]]
model_prefix = "gemini-4-custom"
effective_from = "2026-12-01"
checked_on = "2026-12-28"
input_per_mtok = 3.0
cached_input_per_mtok = 0.5
output_per_mtok = 10.0
"#;
    let cfg = FactoryConfig::parse(toml_text).unwrap();
    assert_eq!(cfg.gemini_prices.len(), 1);
    let builtin = vec![entry("gemini-4-custom", "2026-06-01", 1.0, 0.25, 4.0)];
    let tokens = TokenBreakdown {
        input_tokens: 1_000_000,
        cached_input_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        thinking_tokens: 0,
    };
    assert_eq!(
        estimate_gemini_cost(
            "gemini-4-custom-v1",
            "2026-12-28",
            tokens,
            &builtin,
            &cfg.gemini_prices
        )
        .display(),
        "~$3.00 (estimate)"
    );

    for bad_rate in ["-1.0", "99999.0", "nan", "\"free\""] {
        let bad = format!(
            r#"
[[gemini_prices]]
model_prefix = "gemini-4"
effective_from = "2026-12-01"
checked_on = "2026-12-28"
input_per_mtok = {bad_rate}
cached_input_per_mtok = 0.5
output_per_mtok = 10.0
"#
        );
        assert!(FactoryConfig::parse(&bad).is_err(), "{bad_rate}");
    }
    let bad_date = r#"
[[gemini_prices]]
model_prefix = "gemini-4"
effective_from = "2026/12/01"
checked_on = "2026-12-28"
input_per_mtok = 1.0
cached_input_per_mtok = 0.5
output_per_mtok = 2.0
"#;
    assert!(FactoryConfig::parse(bad_date).is_err());
    let bad_cal = r#"
[[gemini_prices]]
model_prefix = "gemini-4"
effective_from = "2026-02-30"
checked_on = "2026-12-28"
input_per_mtok = 1.0
cached_input_per_mtok = 0.5
output_per_mtok = 2.0
"#;
    assert!(FactoryConfig::parse(bad_cal).is_err());
}

#[test]
fn unknown_gemini_never_shows_zero_and_split_routes_record_separately() {
    let mut sdk_unknown = vec![ModelTokens {
        model: "gemini-99-unknown".into(),
        input: 50_000,
        output: 10_000,
        ..Default::default()
    }];
    price_rows(&mut sdk_unknown, "sdk", "2026-12-28", &[]);
    assert_eq!(sdk_unknown[0].route.as_deref(), Some("sdk"));
    assert_eq!(sdk_unknown[0].cost_source.as_deref(), Some("unknown"));
    assert_eq!(
        classify_cost("gemini-99-unknown", "sdk", "2026-12-28", &sdk_unknown[0]),
        CostEstimate::Unknown
    );
    assert_eq!(
        classify_cost("gemini-99-unknown", "sdk", "2026-12-28", &sdk_unknown[0]).display(),
        "cost unknown"
    );

    let mut sdk_known = vec![ModelTokens {
        model: "gemini-4-neon".into(),
        input: 100_000,
        output: 20_000,
        ..Default::default()
    }];
    price_rows(&mut sdk_known, "sdk", "2026-12-28", &[]);
    assert_eq!(sdk_known[0].route.as_deref(), Some("sdk"));
    assert_eq!(sdk_known[0].cost_source.as_deref(), Some("estimated"));
    assert_eq!(sdk_known[0].price_checked_on.as_deref(), Some("2026-12-28"));
    assert!((sdk_known[0].cost_usd - 0.60).abs() < 1e-6);

    let mut agy = vec![ModelTokens {
        model: "gemini-4-neon".into(),
        input: 50_000,
        output: 10_000,
        ..Default::default()
    }];
    price_rows(&mut agy, "agy", "2026-12-28", &[]);
    assert_eq!(agy[0].route.as_deref(), Some("agy"));
    assert_eq!(agy[0].cost_source.as_deref(), Some("plan"));
    assert_eq!(agy[0].cost_usd, 0.0);
    assert_eq!(
        classify_cost("gemini-4-neon", "agy", "2026-12-28", &agy[0]).display(),
        "Google plan"
    );

    let mut claude = vec![ModelTokens {
        model: "claude-sonnet-5-6".into(),
        input: 50_000,
        output: 10_000,
        cost_usd: 3.10,
        ..Default::default()
    }];
    price_rows(&mut claude, "claude", "2026-12-28", &[]);
    assert_eq!(claude[0].cost_source.as_deref(), Some("reported"));
    assert_eq!(
        classify_cost("claude-sonnet-5-6", "claude", "2026-12-28", &claude[0]).display(),
        "$3.10"
    );
}

#[test]
fn old_records_deserialize_and_footer_shows_gemini_estimates_and_plan() {
    let old_run: WorkerRunRecord = serde_json::from_value(json!({
        "task": "t-1",
        "sprint": "s-1",
        "runner_type": "LOCAL_WORKTREE",
        "external_run_id": null,
        "status": "SUCCESS",
        "tokens_used": 42_000,
        "cost_usd": 0.0,
        "log_path": null
    }))
    .unwrap();
    assert!(old_run.route.is_none());
    assert!(old_run.cost_source.is_none());

    let old_ledger: TokenLedgerRecord = serde_json::from_value(json!({
        "run": "r-1",
        "task": "t-1",
        "sprint": "s-1",
        "slot": 1,
        "model": "gemini-4-neon",
        "input_tokens": 1000,
        "output_tokens": 500,
        "cache_read_tokens": 0,
        "cache_write_tokens": 0,
        "cost_usd": 0.0,
        "at": 100.0
    }))
    .unwrap();
    assert!(old_ledger.route.is_none());
    assert!(old_ledger.price_checked_on.is_none());

    let mut snap = Snapshot::default();
    snap.state.current_sprint = Some("s-1".into());
    snap.runs.insert(
        "c".into(),
        run_row("c", "s-1", 200_000, 3.10, Some("claude"), Some("reported")),
    );
    snap.runs.insert(
        "g".into(),
        run_row("g", "s-1", 112_000, 0.84, Some("sdk"), Some("estimated")),
    );
    snap.runs.insert(
        "a".into(),
        run_row("a", "s-1", 100_000, 0.0, Some("agy"), Some("plan")),
    );
    let wide = footer_lines(&snap, &BudgetConfig::default(), 0, 120);
    assert_eq!(
        wide[1].text,
        "Sprint: 412.0k tok | Claude $3.10 | Gemini ~$0.84 (estimate) | agy: Google plan"
    );
    let narrow = footer_lines(&snap, &BudgetConfig::default(), 0, 50);
    assert!(narrow[1].text.contains("~$3.94"), "{}", narrow[1].text);

    let mut legacy_snap = Snapshot::default();
    legacy_snap.state.current_sprint = Some("s-1".into());
    legacy_snap.runs.insert("old".into(), old_run);
    let legacy_line = footer_lines(&legacy_snap, &BudgetConfig::default(), 0, 120);
    assert!(
        legacy_line[1].text.contains("cost unknown"),
        "{}",
        legacy_line[1].text
    );
}
