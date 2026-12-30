//! Tasks view: filters, table, inline [+ NEW TASK] prompt, and cycle-status action.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{
    HIT_VIEW_ACT_BASE, HIT_VIEW_FILTER_BASE, HIT_VIEW_ROW_BASE, fill_void, first_row, in_scope,
};
use crate::foundry::store::models::{TaskRecord, TaskStatus};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub struct TasksViewState<'a> {
    pub snapshot: &'a Snapshot,
    pub repo_scope: &'a str,
    pub spec_filter: Option<&'a str>,
    pub room_filter: Option<&'a str>,
    pub status_filter: Option<TaskStatus>,
    pub selected: usize,
    pub creating: bool,
    pub new_task_title: &'a str,
    pub palette: &'a Palette,
}

pub fn filtered_tasks<'a>(
    snapshot: &'a Snapshot,
    repo_scope: &str,
    spec_filter: Option<&str>,
    room_filter: Option<&str>,
    status_filter: Option<TaskStatus>,
) -> Vec<&'a TaskRecord> {
    let mut items: Vec<_> = snapshot
        .tasks
        .values()
        .filter(|t| in_scope(repo_scope, t.repo_id.as_deref()))
        .filter(|t| spec_filter.is_none_or(|s| t.spec.as_deref() == Some(s)))
        .filter(|t| room_filter.is_none_or(|r| t.room_id.as_deref() == Some(r)))
        .filter(|t| status_filter.is_none_or(|s| t.status == s))
        .collect();
    items.sort_by(|a, b| a.code.cmp(&b.code).then(a.id.cmp(&b.id)));
    items
}

pub fn render_tasks(area: Rect, buf: &mut Buffer, state: &TasksViewState<'_>, hits: &mut HitMap) {
    let p = state.palette;
    fill_void(area, buf, p);
    if area.height < 3 || area.width < 16 {
        return;
    }

    let filter_summary = format!(
        "SPEC:{}  ROOM:{}  STATUS:{}",
        state.spec_filter.unwrap_or("ALL"),
        state.room_filter.unwrap_or("ALL"),
        state
            .status_filter
            .map_or("ALL".to_string(), |s| format!("{s:?}"))
    );
    buf.set_stringn(
        area.x + 1,
        area.y,
        &filter_summary,
        usize::from(area.width.saturating_sub(16)),
        Style::default().bg(p.bg_header).fg(p.cyan),
    );
    let new_btn = "[+ NEW TASK]";
    let bw = new_btn.len() as u16;
    if area.width > bw + 2 {
        let bx = area.right() - bw - 1;
        buf.set_stringn(
            bx,
            area.y,
            new_btn,
            usize::from(bw),
            Style::default()
                .bg(p.bg_elevated)
                .fg(p.emerald)
                .add_modifier(Modifier::BOLD),
        );
        hits.push(Rect::new(bx, area.y, bw, 1), Hit::Row(HIT_VIEW_FILTER_BASE));
    }

    let items = filtered_tasks(
        state.snapshot,
        state.repo_scope,
        state.spec_filter,
        state.room_filter,
        state.status_filter,
    );
    let mut y = area.y + 1;
    buf.set_stringn(
        area.x + 1,
        y,
        "CODE      TITLE                     REPO        ROOM      STATUS",
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_panel)
            .fg(p.amber)
            .add_modifier(Modifier::BOLD),
    );
    y += 1;

    if items.is_empty() {
        buf.set_stringn(
            area.x + 1,
            y,
            "No tasks match current filters.",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
    } else {
        let first = first_row(state.selected, items.len(), area.height - 3);
        for (idx, t) in items.iter().enumerate().skip(first) {
            if y >= area.bottom().saturating_sub(1) {
                break;
            }
            let bg = if idx == state.selected {
                p.bg_elevated
            } else {
                p.bg_panel
            };
            let status_color = match t.status {
                TaskStatus::Merged => p.emerald,
                TaskStatus::BlockedUser | TaskStatus::Failed => p.crimson,
                TaskStatus::InReview | TaskStatus::WaitingCi | TaskStatus::MergeReady => p.cyan,
                _ => p.white,
            };
            let row = format!(
                "{:<9} {:<25} {:<11} {:<9} {:?}",
                clean(&t.code),
                clean(&t.title).chars().take(24).collect::<String>(),
                t.repo_id.as_deref().unwrap_or("—"),
                t.room_id.as_deref().unwrap_or("—"),
                t.status
            );
            buf.set_stringn(
                area.x + 1,
                y,
                &row,
                usize::from(area.width.saturating_sub(11)),
                Style::default().bg(bg).fg(status_color),
            );
            let cyc = "[CYCLE]";
            let cw = cyc.len() as u16;
            if area.width > cw + 2 {
                let cx = area.right() - cw - 1;
                buf.set_stringn(
                    cx,
                    y,
                    cyc,
                    usize::from(cw),
                    Style::default().bg(bg).fg(p.amber),
                );
                hits.push(Rect::new(cx, y, cw, 1), Hit::Row(HIT_VIEW_ACT_BASE + idx));
            }
            hits.push(
                Rect::new(area.x + 1, y, area.width.saturating_sub(cw + 3), 1),
                Hit::Row(HIT_VIEW_ROW_BASE + idx),
            );
            y += 1;
        }
    }

    let foot_y = area.bottom() - 1;
    let footer = if state.creating {
        format!(
            "> NEW TASK TITLE: {}_  (Enter save · Esc cancel)",
            clean(state.new_task_title)
        )
    } else {
        "Enter open · n new task · c cycle status · x clear filters".to_string()
    };
    buf.set_stringn(
        area.x + 1,
        foot_y,
        &footer,
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(if state.creating {
                p.bg_header
            } else {
                p.bg_panel
            })
            .fg(if state.creating { p.emerald } else { p.slate }),
    );
}
