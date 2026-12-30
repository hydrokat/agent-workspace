//! Multi-repo Sprints view: burndown bars, per-repo progress, and room workload counts.

use std::collections::BTreeMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{HIT_VIEW_ROW_BASE, fill_void, first_row, in_scope, list_hint};
use crate::foundry::store::Table;
use crate::foundry::tui::app::{Progress, Snapshot};
use crate::foundry::tui::telemetry::ascii_bar;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

/// The sprints in the order they are listed.
pub fn listed_sprints(snapshot: &Snapshot) -> Vec<(&str, &Progress)> {
    let mut sprints: Vec<_> = snapshot
        .progress
        .iter()
        .filter(|((table, _), _)| *table == Table::Sprint)
        .map(|((_, id), prog)| (id.as_str(), prog))
        .collect();
    sprints.sort_by_key(|(id, _)| *id);
    sprints
}

pub fn render_sprints(
    area: Rect,
    buf: &mut Buffer,
    snapshot: &Snapshot,
    repo_scope: &str,
    selected: usize,
    p: &Palette,
    hits: &mut HitMap,
) {
    fill_void(area, buf, p);
    if area.height < 3 || area.width < 16 {
        return;
    }

    let sprints = listed_sprints(snapshot);
    let mut y = area.y + 1;
    buf.set_stringn(
        area.x + 1,
        area.y,
        "SPRINT                    STATUS       BURNDOWN           TASKS",
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_header)
            .fg(p.amber)
            .add_modifier(Modifier::BOLD),
    );

    if sprints.is_empty() {
        buf.set_stringn(
            area.x + 1,
            y,
            "No sprints tracked yet.",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
        return;
    }

    list_hint(area, buf, "Enter open · ↑/↓ select", p);
    let rows = area.height.saturating_sub(4).max(1);
    let first = first_row(selected, sprints.len(), rows);
    let list_end = y + rows;
    for (idx, (id, prog)) in sprints.iter().enumerate().skip(first) {
        if y >= list_end {
            break;
        }
        let tasks: Vec<_> = snapshot
            .tasks
            .values()
            .filter(|t| t.sprint.as_deref() == Some(*id))
            .filter(|t| in_scope(repo_scope, t.repo_id.as_deref()))
            .collect();
        let done = tasks.iter().filter(|t| t.status.is_finished()).count();
        let total = tasks.len();
        let pct = if total > 0 {
            (done as f32 / total as f32) * 100.0
        } else {
            prog.percent as f32
        };
        let bg = if idx == selected {
            p.bg_elevated
        } else {
            p.bg_panel
        };
        let line = format!(
            "{:<24} {:<12} {} {:>3.0}%   {done}/{total}",
            clean(id),
            clean(&prog.status),
            ascii_bar(pct, 10),
            pct
        );
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(2)),
            Style::default()
                .bg(bg)
                .fg(if idx == selected { p.amber } else { p.white }),
        );
        hits.push(
            Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
            Hit::Row(HIT_VIEW_ROW_BASE + idx),
        );
        y += 1;
    }

    y += 1;
    if y + 1 < area.bottom() {
        let mut by_room: BTreeMap<&str, usize> = BTreeMap::new();
        for task in snapshot.tasks.values() {
            if in_scope(repo_scope, task.repo_id.as_deref()) {
                let r = task.room_id.as_deref().unwrap_or("FORGE");
                *by_room.entry(r).or_default() += 1;
            }
        }
        let summary = by_room
            .into_iter()
            .map(|(r, c)| format!("{r}:{c}"))
            .collect::<Vec<_>>()
            .join("  ");
        buf.set_stringn(
            area.x + 1,
            y,
            format!("ROOM WORKLOAD: {summary}"),
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.cyan),
        );
    }
}
