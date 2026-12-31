//! Right column overview: Factory Telemetry, Repositories, and Active Agents.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::app::Snapshot;
use super::footer::{BudgetConfig, total_tokens};
use super::fortress::floor6::whereabouts;
use super::fortress::walkers::is_despawned;
use super::telemetry::{HostMetrics, ascii_bar};
use super::theme::{Palette, parse_hex_color};
use crate::foundry::store::models::SlotStatus;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_TELEM_TOK: usize = 12_000;
pub const HIT_TELEM_SPRINT: usize = 12_001;
pub const HIT_TELEM_SPEC: usize = 12_002;
pub const HIT_TELEM_TASK: usize = 12_003;
pub const HIT_REPO_BASE: usize = 12_100;
pub const HIT_AGENT_BASE: usize = 12_200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectorTarget {
    Room(String),
    Agent(u32),
    Repo(String),
    Sprint(String),
    Spec(String),
    Task(String),
    Idea(String),
    Query(String),
    Pr(String),
    Settings,
}

pub struct RightColumnState<'a> {
    pub snapshot: &'a Snapshot,
    pub metrics: HostMetrics,
    pub budget: BudgetConfig,
    pub repo_scope: &'a str,
    pub selected: &'a InspectorTarget,
    pub palette: &'a Palette,
    pub focused: bool,
}

pub fn render_header(
    area: Rect,
    y: u16,
    buf: &mut Buffer,
    title: &str,
    right: &str,
    right_color: ratatui::style::Color,
    p: &Palette,
) {
    if y >= area.bottom() || area.width == 0 {
        return;
    }
    let bg = Style::default().bg(p.bg_header).fg(p.amber);
    for x in area.x..area.right() {
        buf[(x, y)].set_symbol(" ").set_style(bg);
    }
    buf.set_stringn(
        area.x + 1,
        y,
        title,
        usize::from(area.width.saturating_sub(2)),
        bg.add_modifier(Modifier::BOLD),
    );
    let rw = right.chars().count() as u16;
    if area.width > rw + title.len() as u16 + 3 {
        buf.set_stringn(
            area.right() - rw - 1,
            y,
            right,
            usize::from(rw),
            Style::default().bg(p.bg_header).fg(right_color),
        );
    }
}

pub fn render_overview(
    area: Rect,
    buf: &mut Buffer,
    state: &RightColumnState<'_>,
    hits: &mut HitMap,
) -> Rect {
    let p = state.palette;
    let fill = Style::default().bg(p.bg_panel).fg(p.white);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].set_symbol(" ").set_style(fill);
        }
    }
    if area.height < 6 || area.width < 16 {
        return Rect::new(area.x, area.bottom(), area.width, 0);
    }

    let mut y = area.y;
    let title = if state.focused {
        "FACTORY TELEMETRY *"
    } else {
        "FACTORY TELEMETRY"
    };
    render_header(area, y, buf, title, "LIVE", p.emerald, p);
    y += 1;

    let cpu_color = if state.metrics.cpu_pct > 80.0 {
        p.crimson
    } else if state.metrics.cpu_pct > 65.0 {
        p.amber
    } else {
        p.emerald
    };
    let cpu_line = if state.metrics.sampled {
        format!(
            "CPU {} {:>3.0}%",
            ascii_bar(state.metrics.cpu_pct, 8),
            state.metrics.cpu_pct
        )
    } else {
        "CPU [░░░░░░░░] --%".to_string()
    };
    buf.set_stringn(
        area.x + 1,
        y,
        &cpu_line,
        usize::from(area.width.saturating_sub(2)),
        Style::default().bg(p.bg_void).fg(cpu_color),
    );
    y += 1;

    let ram_line = if state.metrics.sampled {
        format!(
            "RAM {} {:.1}/{:.0}G",
            ascii_bar(state.metrics.ram_pct(), 8),
            state.metrics.ram_used_gb,
            state.metrics.ram_total_gb
        )
    } else {
        "RAM [░░░░░░░░] --".to_string()
    };
    buf.set_stringn(
        area.x + 1,
        y,
        &ram_line,
        usize::from(area.width.saturating_sub(2)),
        Style::default().bg(p.bg_void).fg(p.cyan),
    );
    y += 1;

    let tokens = total_tokens(state.snapshot);
    let arrow = if std::env::var("TANDEM_ASCII").is_ok_and(|v| v == "1") {
        ">"
    } else {
        "▸"
    };
    let tok_line = match state.budget.token_limit {
        Some(limit) if limit > 0 => {
            let pct = (tokens as f32 / limit as f32) * 100.0;
            format!("TOK {} {:>3.0}% {arrow}", ascii_bar(pct, 8), pct.min(999.0))
        }
        _ => format!("TOK {tokens} {arrow}"),
    };
    buf.set_stringn(
        area.x + 1,
        y,
        &tok_line,
        usize::from(area.width.saturating_sub(2)),
        Style::default().bg(p.bg_void).fg(p.cyan),
    );
    hits.push(Rect::new(area.x, y, area.width, 1), Hit::Row(HIT_TELEM_TOK));
    y += 1;

    let sprint_label = state
        .snapshot
        .tui_state
        .focus_sprint
        .as_deref()
        .or(state.snapshot.state.current_sprint.as_deref())
        .unwrap_or("—");
    if y < area.bottom() {
        let line = format!("Sprint: {}", clean(sprint_label));
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.cyan),
        );
        hits.push(
            Rect::new(area.x, y, area.width, 1),
            Hit::Row(HIT_TELEM_SPRINT),
        );
        y += 1;
    }

    let spec_label = state
        .snapshot
        .tui_state
        .focus_spec
        .as_deref()
        .unwrap_or("—");
    if y < area.bottom() {
        let line = format!("Spec:   {}", clean(spec_label));
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.cyan),
        );
        hits.push(
            Rect::new(area.x, y, area.width, 1),
            Hit::Row(HIT_TELEM_SPEC),
        );
        y += 1;
    }

    let task_label = state
        .snapshot
        .tui_state
        .focus_task
        .as_deref()
        .unwrap_or("—");
    if y < area.bottom() {
        let line = format!("Task:   {}", clean(task_label));
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.cyan),
        );
        hits.push(
            Rect::new(area.x, y, area.width, 1),
            Hit::Row(HIT_TELEM_TASK),
        );
        y += 1;
    }

    let repos_count = state.snapshot.repos.len();
    render_header(
        area,
        y,
        buf,
        "REPOSITORIES",
        &format!("{repos_count} ACTIVE"),
        p.cyan,
        p,
    );
    y += 1;
    let max_repo_rows = ((area.bottom().saturating_sub(y)) / 3).clamp(1, 5) as usize;
    let mut repos: Vec<_> = state.snapshot.repos.values().collect();
    repos.sort_by(|a, b| a.name.cmp(&b.name));
    if repos.is_empty() && y < area.bottom() {
        buf.set_stringn(
            area.x + 1,
            y,
            "No repos registered",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_panel).fg(p.slate),
        );
        y += 1;
    } else {
        for (idx, repo) in repos.into_iter().take(max_repo_rows).enumerate() {
            if y >= area.bottom() {
                break;
            }
            let selected = matches!(state.selected, InspectorTarget::Repo(id) if id == &repo.id);
            let row_bg = if selected { p.bg_elevated } else { p.bg_panel };
            let row_style = Style::default().bg(row_bg).fg(p.white);
            for x in area.x..area.right() {
                buf[(x, y)].set_symbol(" ").set_style(row_style);
            }
            let dot_color = parse_hex_color(&repo.color, p.cyan);
            buf.set_stringn(
                area.x + 1,
                y,
                "●",
                1,
                Style::default().bg(row_bg).fg(dot_color),
            );
            let label = format!(" {} ({})", clean(&repo.name), clean(&repo.branch));
            buf.set_stringn(
                area.x + 2,
                y,
                &label,
                usize::from(area.width.saturating_sub(10)),
                row_style,
            );
            let ci = clean(&repo.ci_status);
            let ci_color = match ci.as_str() {
                "PASS" | "PASSED" => p.emerald,
                "FAIL" => p.crimson,
                _ => p.amber,
            };
            let ci_w = ci.len().min(6) as u16;
            if area.width > ci_w + 2 {
                buf.set_stringn(
                    area.right() - ci_w - 1,
                    y,
                    &ci,
                    usize::from(ci_w),
                    Style::default()
                        .bg(row_bg)
                        .fg(ci_color)
                        .add_modifier(Modifier::BOLD),
                );
            }
            hits.push(
                Rect::new(area.x, y, area.width, 1),
                Hit::Row(HIT_REPO_BASE + idx),
            );
            y += 1;
        }
    }

    let mut slots: Vec<_> = state
        .snapshot
        .slots
        .values()
        .filter(|s| !is_despawned(s))
        .filter(|s| {
            state.repo_scope == "ALL" || s.repo_id.as_deref().is_none_or(|r| r == state.repo_scope)
        })
        .collect();
    slots.sort_by_key(|s| s.slot_index);
    let everyone = state.snapshot.slots.values();
    let total_slots = everyone.filter(|s| !is_despawned(s)).count();
    render_header(
        area,
        y,
        buf,
        "ACTIVE AGENTS",
        &format!("{}/{total_slots}", slots.len()),
        p.emerald,
        p,
    );
    y += 1;
    let max_agent_rows = ((area.bottom().saturating_sub(y)) / 2).clamp(1, 6) as usize;
    for slot in slots.into_iter().take(max_agent_rows) {
        if y >= area.bottom() {
            break;
        }
        let selected = matches!(state.selected, InspectorTarget::Agent(i) if *i == slot.slot_index);
        let row_bg = if selected { p.bg_elevated } else { p.bg_panel };
        let status_color = match slot.status {
            SlotStatus::Working => p.emerald,
            SlotStatus::BlockedUser => p.amber,
            SlotStatus::Error => p.crimson,
            SlotStatus::WakingUp => p.cyan,
            _ => p.slate,
        };
        for x in area.x..area.right() {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(row_bg));
        }
        let room = whereabouts(slot);
        let name = clean(&slot.dwarf_name);
        let line = format!("● {name}");
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(room.len() as u16 + 3)),
            Style::default().bg(row_bg).fg(status_color),
        );
        let rw = room.len() as u16;
        if area.width > rw + 3 {
            buf.set_stringn(
                area.right() - rw - 1,
                y,
                room,
                usize::from(rw),
                Style::default().bg(row_bg).fg(p.slate),
            );
        }
        hits.push(
            Rect::new(area.x, y, area.width, 1),
            Hit::Row(HIT_AGENT_BASE + slot.slot_index as usize),
        );
        y += 1;
    }

    Rect::new(area.x, y, area.width, area.bottom().saturating_sub(y))
}
