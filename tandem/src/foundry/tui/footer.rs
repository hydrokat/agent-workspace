//! The status strip and the token footer. Both are worked out from what the
//! screen already holds, so drawing them reads nothing.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use ratatui::style::{Color, Style};
use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use super::app::Snapshot;
use super::fortress::render::plain_line;
use crate::foundry::orchestrator::merge::Readiness;
use crate::foundry::orchestrator::pr_status::{PrStatus, badge as status_badge};
use crate::foundry::store::models::*;

/// Narrower than this, the strip and the footer are abbreviated.
const WIDE: u16 = 80;
const BAR: usize = 15;
const NARROW_BAR: usize = 12;

/// The token ceiling: `token_budget` in `.factory/config.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetConfig {
    pub token_limit: Option<u64>,
}

impl BudgetConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.message().to_string())
    }
}

/// At least 80% of a limit that is set.
pub fn is_quota_warning(used: u64, limit: u64) -> bool {
    limit > 0 && u128::from(used) * 100 >= u128::from(limit) * 80
}

pub fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn short(number: u64) -> String {
    match number {
        0..1_000 => number.to_string(),
        1_000..1_000_000 => format!("{:.1}k", number as f64 / 1_000.0),
        _ => format!("{:.1}M", number as f64 / 1_000_000.0),
    }
}

pub fn total_tokens(snapshot: &Snapshot) -> u64 {
    snapshot
        .runs
        .values()
        .fold(0, |sum, run| sum.saturating_add(run.tokens_used))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderQuotaRow {
    pub label: String,
    pub tokens: u64,
    pub cost_usd: f64,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentQuotaRow {
    pub name: String,
    pub room: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaBreakdown {
    pub used: u64,
    pub limit: Option<u64>,
    pub total_cost_usd: f64,
    pub providers: Vec<ProviderQuotaRow>,
    pub agents: Vec<AgentQuotaRow>,
}

pub fn quota_breakdown(
    snapshot: &Snapshot,
    config: &crate::foundry::config::FactoryConfig,
    budget: &BudgetConfig,
) -> QuotaBreakdown {
    let mut claude_tok = 0u64;
    let mut claude_usd = 0.0f64;
    let mut gemini_tok = 0u64;
    let mut gemini_usd = 0.0f64;
    let mut agy_tok = 0u64;
    let mut by_agent: BTreeMap<(String, String), u64> = BTreeMap::new();

    for run in snapshot.runs.values() {
        let tok = run.tokens_used;
        let cost = if run.cost_usd.is_finite() && run.cost_usd > 0.0 {
            run.cost_usd
        } else {
            0.0
        };
        match run.route.as_deref() {
            Some("agy") => {
                agy_tok = agy_tok.saturating_add(tok);
            }
            Some("sdk") => {
                gemini_tok = gemini_tok.saturating_add(tok);
                gemini_usd += cost;
            }
            _ => {
                claude_tok = claude_tok.saturating_add(tok);
                claude_usd += cost;
            }
        }
        let slot = snapshot.slots.values().find(|s| {
            s.current_task.as_deref() == Some(run.task.as_str())
                || s.last_task.as_deref() == Some(run.task.as_str())
        });
        let name = slot.map(|s| s.dwarf_name.clone()).unwrap_or_else(|| {
            crate::factory::redact::redact(
                &crate::sanitize::clean(&run.task),
                &crate::factory::redact::RedactContext::from_env(),
            )
            .into_string()
        });
        let room = slot.map(|s| s.room.clone()).unwrap_or_else(|| "—".into());
        let entry = by_agent.entry((name, room)).or_insert(0);
        *entry = entry.saturating_add(tok);
    }

    let mut agents: Vec<AgentQuotaRow> = by_agent
        .into_iter()
        .map(|((name, room), tokens)| AgentQuotaRow { name, room, tokens })
        .collect();
    agents.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));

    QuotaBreakdown {
        used: claude_tok
            .saturating_add(gemini_tok)
            .saturating_add(agy_tok),
        limit: budget.token_limit.filter(|&l| l > 0),
        total_cost_usd: claude_usd + gemini_usd,
        providers: vec![
            ProviderQuotaRow {
                label: "Claude (SDK)".into(),
                tokens: claude_tok,
                cost_usd: claude_usd,
                enabled: true,
            },
            ProviderQuotaRow {
                label: "Gemini (SDK)".into(),
                tokens: gemini_tok,
                cost_usd: gemini_usd,
                enabled: config.gemini_sdk_enabled,
            },
            ProviderQuotaRow {
                label: "Gemini (agy)".into(),
                tokens: agy_tok,
                cost_usd: 0.0,
                enabled: config.agy_enabled,
            },
        ],
        agents,
    }
}

pub struct FooterLine {
    pub text: String,
    pub style: Style,
}

fn bar(used: u64, limit: u64, width: usize) -> String {
    let filled = (u128::from(used) * width as u128 / u128::from(limit.max(1))) as usize;
    let filled = filled.min(width);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(width - filled))
}

fn quota_line(used: u64, budget: &BudgetConfig, width: u16) -> FooterLine {
    let wide = width >= WIDE;
    let Some(limit) = budget.token_limit.filter(|limit| *limit > 0) else {
        let hint = if wide {
            " · no limit set (.factory/config.toml)"
        } else {
            " · no limit set"
        };
        return FooterLine {
            text: format!("TOKENS: {}{hint}", thousands(used)),
            style: Style::default(),
        };
    };
    let percent = used as f64 * 100.0 / limit as f64;
    let over = used >= limit;
    let warning = is_quota_warning(used, limit);
    let note = match (over, warning, wide) {
        (true, _, true) => " ⚠ OVER BUDGET",
        (true, _, false) => " ⚠ OVER",
        (false, true, true) => " ⚠ QUOTA ≥80%",
        (false, true, false) => " ⚠ ≥80%",
        _ => "",
    };
    let text = if wide {
        format!(
            "TOKENS: {} / {} {} {percent:.1}%{note}",
            thousands(used),
            thousands(limit),
            bar(used, limit, BAR)
        )
    } else {
        format!(
            "TOKENS {} {percent:.1}%{note}",
            bar(used, limit, NARROW_BAR)
        )
    };
    let critical = u128::from(used) * 100 >= u128::from(limit) * 95;
    let style = match (critical, warning) {
        (true, _) => Style::default().fg(Color::Red),
        (false, true) => Style::default().fg(Color::Yellow),
        _ => Style::default(),
    };
    FooterLine { text, style }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SprintCostSummary {
    pub claude_usd: f64,
    pub gemini_usd: f64,
    pub gemini_estimated: bool,
    pub gemini_unknown: bool,
    pub has_agy: bool,
}

impl SprintCostSummary {
    pub fn has_gemini_or_agy(&self) -> bool {
        self.gemini_estimated || self.gemini_unknown || self.has_agy
    }
}

pub fn sprint_cost_summary(snapshot: &Snapshot) -> SprintCostSummary {
    let sprint = snapshot.state.current_sprint.as_deref();
    let mut out = SprintCostSummary::default();
    for run in snapshot.runs.values() {
        if sprint.is_some() && run.sprint.as_deref() != sprint {
            continue;
        }
        match (run.route.as_deref(), run.cost_source.as_deref()) {
            (Some("agy"), _) | (_, Some("plan")) => out.has_agy = true,
            (_, Some("estimated")) => {
                out.gemini_estimated = true;
                out.gemini_usd += run.cost_usd.max(0.0);
            }
            (_, Some("unknown")) => out.gemini_unknown = true,
            (Some("sdk"), _) => {
                if run.cost_usd > 0.0 {
                    out.gemini_estimated = true;
                    out.gemini_usd += run.cost_usd;
                } else {
                    out.gemini_unknown = true;
                }
            }
            (None, None) if run.cost_usd == 0.0 && run.tokens_used > 0 => {
                out.gemini_unknown = true;
            }
            _ => out.claude_usd += run.cost_usd.max(0.0),
        }
    }
    out
}

/// The quota bar, then where the tokens went. `baseline` is what had already been
/// used when the screen opened.
pub fn footer_lines(
    snapshot: &Snapshot,
    budget: &BudgetConfig,
    baseline: u64,
    width: u16,
) -> [FooterLine; 2] {
    let total = total_tokens(snapshot);
    let sprint = snapshot.state.current_sprint.as_deref();
    let sprint_tokens = snapshot
        .runs
        .values()
        .filter(|run| sprint.is_some() && run.sprint.as_deref() == sprint)
        .fold(0u64, |sum, run| sum.saturating_add(run.tokens_used));
    let session = total.saturating_sub(baseline);
    // Not `sum`, which gives -0.0 for no runs.
    let cost = snapshot
        .runs
        .values()
        .fold(0.0, |sum, run| sum + run.cost_usd);
    let costs = sprint_cost_summary(snapshot);
    let in_quarters = snapshot
        .slots
        .values()
        .filter(|s| s.status == SlotStatus::TerminatedQuarters)
        .count();
    let active = snapshot
        .slots
        .values()
        .filter(|s| matches!(s.status, SlotStatus::Working | SlotStatus::WakingUp))
        .count();
    let text = if costs.has_gemini_or_agy() {
        if width >= WIDE {
            let mut parts = vec![format!("Sprint: {} tok", short(sprint_tokens))];
            if costs.claude_usd > 0.0 {
                parts.push(format!("Claude ${:.2}", costs.claude_usd));
            }
            if costs.gemini_estimated {
                parts.push(format!("Gemini ~${:.2} (estimate)", costs.gemini_usd));
            }
            if costs.gemini_unknown {
                parts.push("Gemini: cost unknown".to_string());
            }
            if costs.has_agy {
                parts.push("agy: Google plan".to_string());
            }
            parts.join(" | ")
        } else {
            let total_usd = costs.claude_usd + costs.gemini_usd;
            let cost_label = if costs.gemini_estimated {
                format!("~${total_usd:.2}")
            } else if costs.gemini_unknown && total_usd == 0.0 {
                "cost unknown".to_string()
            } else {
                format!("${total_usd:.2}")
            };
            format!(
                "Sprint {} | Session {} | {cost_label}",
                short(sprint_tokens),
                short(session)
            )
        }
    } else if width >= WIDE {
        format!(
            "Sprint: {} | Session: {} | Active: {active} | Quarters: {in_quarters} (0 tok) | ${cost:.2}",
            short(sprint_tokens),
            short(session)
        )
    } else {
        format!(
            "Sprint {} | Session {} | ${cost:.2}",
            short(sprint_tokens),
            short(session)
        )
    };
    [
        quota_line(total, budget, width),
        FooterLine {
            text,
            style: Style::default(),
        },
    ]
}

fn open_worktrees(snapshot: &Snapshot) -> usize {
    snapshot
        .tasks
        .values()
        .filter(|t| !t.status.is_finished())
        .filter_map(|t| t.worktree_path.as_deref())
        .collect::<BTreeSet<_>>()
        .len()
}

/// Finished tasks, all tasks and the share of ticked objectives, for the current
/// sprint or for everything when there is none.
fn progress(snapshot: &Snapshot) -> (usize, usize, u64) {
    let sprint = snapshot.state.current_sprint.as_deref();
    let tasks: Vec<&TaskRecord> = snapshot
        .tasks
        .values()
        .filter(|t| sprint.is_none() || t.sprint.as_deref() == sprint)
        .collect();
    let done = tasks.iter().filter(|t| t.status.is_finished()).count();
    let (ticked, objectives) = tasks.iter().fold((0u64, 0u64), |(a, b), t| {
        (
            a + u64::from(t.objectives_done),
            b + u64::from(t.objectives_total),
        )
    });
    let percent = (ticked * 100).checked_div(objectives).unwrap_or(0);
    (done, tasks.len(), percent)
}

fn badge(snapshot: &Snapshot, pr: &PullRequestRecord) -> String {
    let sign = match pr.provider {
        VcsProvider::Github => '#',
        VcsProvider::Gitlab => '!',
    };
    let waiting_on_runner = pr.task.is_some()
        && snapshot.questions.values().any(|q| {
            q.kind == QuestionKind::CiRunnerIssue
                && q.status == QuestionStatus::Pending
                && q.task == pr.task
        });
    let state = match (pr.state, pr.ci_status.as_str()) {
        (PrState::Merged, _) => "merged",
        (PrState::Closed, _) => "closed",
        _ if waiting_on_runner => "⏸Runner",
        (_, "PASSED") => "✔",
        (_, "FAILED") => "✖CI",
        (_, "PENDING" | "RUNNING") => "⏳CI",
        _ => "no CI",
    };
    format!("{sign}{}[{state}]", pr.pr_number)
}

pub fn strip_line(snapshot: &Snapshot, width: u16) -> String {
    strip_with(snapshot, width, &BTreeMap::new(), false)
}

/// The strip with each request's merge-ability, once the forge has been asked.
pub fn strip_with(
    snapshot: &Snapshot,
    width: u16,
    statuses: &BTreeMap<String, PrStatus>,
    ascii: bool,
) -> String {
    let (done, tasks, percent) = progress(snapshot);
    let worktrees = open_worktrees(snapshot);
    if width < WIDE {
        return format!("PRs:{} WT:{worktrees} {percent}%", snapshot.prs.len());
    }
    let waiting = snapshot
        .prs
        .keys()
        .filter_map(|id| statuses.get(id))
        .filter(|s| matches!(s.verdict, Some(Readiness::Ready { .. })))
        .count();
    let waiting = if waiting == 0 {
        String::new()
    } else {
        format!(" | {waiting} to merge")
    };
    let tail = format!("{waiting} | Worktrees: {worktrees} | {done}/{tasks} · {percent}% Done");
    let mut requests: Vec<&PullRequestRecord> = snapshot.prs.values().collect();
    requests.sort_by_key(|pr| {
        (
            pr.state != PrState::Open,
            pr.provider == VcsProvider::Gitlab,
            pr.pr_number,
        )
    });
    let mut line = String::from("PRs/MRs:");
    let room = usize::from(width).saturating_sub(tail.width() + " +999".len());
    for (shown, pr) in requests.iter().enumerate() {
        let text = match statuses.get(&pr.id) {
            Some(status) => format!(
                "{}{}[{}]",
                if pr.provider == VcsProvider::Gitlab {
                    '!'
                } else {
                    '#'
                },
                pr.pr_number,
                status_badge(status, ascii)
            ),
            None => badge(snapshot, pr),
        };
        let badge = plain_line(&text);
        if line.width() + 1 + badge.width() > room {
            line.push_str(&format!(" +{}", requests.len() - shown));
            break;
        }
        line.push(' ');
        line.push_str(&badge);
    }
    if requests.is_empty() {
        line.push_str(" none");
    }
    line + &tail
}
