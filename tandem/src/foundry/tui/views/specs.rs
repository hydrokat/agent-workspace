//! Specs view: SINGLE/MULTI-REPO badges, progress bar, and [FILTER TASKS ->] button.

use std::collections::BTreeSet;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{HIT_VIEW_ACT_BASE, HIT_VIEW_ROW_BASE, fill_void, first_row, list_hint};
use crate::foundry::store::Table;
use crate::foundry::tui::app::{Progress, Snapshot};
use crate::foundry::tui::telemetry::ascii_bar;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

fn spec_repos<'a>(snapshot: &'a Snapshot, spec: &str) -> BTreeSet<&'a str> {
    snapshot
        .tasks
        .values()
        .filter(|t| t.spec.as_deref() == Some(spec))
        .filter_map(|t| t.repo_id.as_deref())
        .collect()
}

/// The specs in scope, in the order they are listed.
pub fn filtered_specs<'a>(
    snapshot: &'a Snapshot,
    repo_scope: &str,
) -> Vec<(&'a str, &'a Progress)> {
    let mut specs: Vec<_> = snapshot
        .progress
        .iter()
        .filter(|((table, _), _)| *table == Table::Spec)
        .map(|((_, id), prog)| (id.as_str(), prog))
        .filter(|(id, _)| {
            let repos = spec_repos(snapshot, id);
            repo_scope == "ALL" || repos.is_empty() || repos.contains(repo_scope)
        })
        .collect();
    specs.sort_by_key(|(id, _)| *id);
    specs
}

pub fn render_specs(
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

    buf.set_stringn(
        area.x + 1,
        area.y,
        "SPEC                      SCOPE       STATUS       PROGRESS",
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_header)
            .fg(p.amber)
            .add_modifier(Modifier::BOLD),
    );

    let specs = filtered_specs(snapshot, repo_scope);
    let mut y = area.y + 1;
    if specs.is_empty() {
        buf.set_stringn(
            area.x + 1,
            y,
            "No specs tracked yet.",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
        return;
    }

    list_hint(area, buf, "Enter open · ↑/↓ select", p);
    let first = first_row(selected, specs.len(), area.height - 2);
    for (idx, (id, prog)) in specs.iter().enumerate().skip(first) {
        if y >= area.bottom().saturating_sub(1) {
            break;
        }
        let repos = spec_repos(snapshot, id);
        let scope_badge = if repos.len() > 1 {
            "MULTI-REPO"
        } else {
            "SINGLE"
        };
        let bg = if idx == selected {
            p.bg_elevated
        } else {
            p.bg_panel
        };
        let line = format!(
            "{:<24} {:<11} {:<12} {} {:>3.0}%",
            clean(id),
            scope_badge,
            clean(&prog.status),
            ascii_bar(prog.percent as f32, 8),
            prog.percent
        );
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(18)),
            Style::default()
                .bg(bg)
                .fg(if idx == selected { p.amber } else { p.white }),
        );
        let act = "[FILTER TASKS →]";
        let aw = act.chars().count() as u16;
        if area.width > aw + 3 {
            let ax = area.right() - aw - 1;
            buf.set_stringn(
                ax,
                y,
                act,
                usize::from(aw),
                Style::default().bg(bg).fg(p.cyan),
            );
            hits.push(Rect::new(ax, y, aw, 1), Hit::Row(HIT_VIEW_ACT_BASE + idx));
        }
        hits.push(
            Rect::new(area.x + 1, y, area.width.saturating_sub(aw + 3), 1),
            Hit::Row(HIT_VIEW_ROW_BASE + idx),
        );
        y += 1;
    }
}
