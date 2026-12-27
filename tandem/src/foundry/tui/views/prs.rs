//! Pull Requests view: coordinated multi-repo merge sets and per-PR approve/merge actions.

use std::collections::BTreeSet;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{
    HIT_VIEW_ACT_BASE, HIT_VIEW_ACT2_BASE, HIT_VIEW_FILTER_BASE, HIT_VIEW_ROW_BASE, fill_void,
    in_scope,
};
use crate::foundry::store::models::{PrState, PullRequestRecord};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub fn filtered_prs<'a>(snapshot: &'a Snapshot, repo_scope: &str) -> Vec<&'a PullRequestRecord> {
    let mut items: Vec<_> = snapshot
        .prs
        .values()
        .filter(|pr| in_scope(repo_scope, pr.repo_id.as_deref()))
        .collect();
    items.sort_by_key(|pr| {
        (
            pr.state != PrState::Open,
            pr.merge_order.unwrap_or(999),
            pr.pr_number,
        )
    });
    items
}

pub fn render_prs(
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

    let items = filtered_prs(snapshot, repo_scope);
    let groups: BTreeSet<&str> = items
        .iter()
        .filter(|pr| pr.state == PrState::Open)
        .filter_map(|pr| pr.merge_set.as_deref())
        .collect();

    let mut y = area.y;
    let mut tx = area.x + 1;
    buf.set_stringn(
        tx,
        y,
        "MERGE SETS: ",
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_header)
            .fg(p.amber)
            .add_modifier(Modifier::BOLD),
    );
    tx += 12;
    if groups.is_empty() {
        buf.set_stringn(
            tx,
            y,
            "(none)",
            usize::from(area.right().saturating_sub(tx)),
            Style::default().bg(p.bg_header).fg(p.slate),
        );
    } else {
        for (idx, group) in groups.iter().enumerate() {
            let tag = format!("[MERGE SET: {}]", clean(group));
            let w = tag.chars().count() as u16;
            if tx + w >= area.right() {
                break;
            }
            buf.set_stringn(
                tx,
                y,
                &tag,
                usize::from(w),
                Style::default()
                    .bg(p.bg_elevated)
                    .fg(p.emerald)
                    .add_modifier(Modifier::BOLD),
            );
            hits.push(Rect::new(tx, y, w, 1), Hit::Row(HIT_VIEW_FILTER_BASE + idx));
            tx = tx.saturating_add(w + 1);
        }
    }
    y += 1;

    buf.set_stringn(
        area.x + 1,
        y,
        "PR     BRANCH                  CI      REVIEW     STATE   GROUP",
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
            "No pull requests tracked.",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
        return;
    }

    for (idx, pr) in items.iter().enumerate() {
        if y >= area.bottom().saturating_sub(1) {
            break;
        }
        let bg = if idx == selected {
            p.bg_elevated
        } else {
            p.bg_panel
        };
        let line = format!(
            "#{:<5} {:<23} {:<7} {:<10} {:<7} {}",
            pr.pr_number,
            clean(&pr.head_branch).chars().take(22).collect::<String>(),
            clean(&pr.ci_status),
            clean(&pr.review_status),
            format!("{:?}", pr.state),
            pr.merge_set.as_deref().unwrap_or("—")
        );
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(20)),
            Style::default()
                .bg(bg)
                .fg(if idx == selected { p.amber } else { p.white }),
        );
        if pr.state == PrState::Open && area.width > 20 {
            let merge = "[MERGE]";
            let appr = "[APPROVE]";
            let mx = area.right() - merge.len() as u16 - 1;
            let ax = mx - appr.len() as u16 - 1;
            buf.set_stringn(ax, y, appr, appr.len(), Style::default().bg(bg).fg(p.cyan));
            buf.set_stringn(
                mx,
                y,
                merge,
                merge.len(),
                Style::default().bg(bg).fg(p.emerald),
            );
            hits.push(
                Rect::new(ax, y, appr.len() as u16, 1),
                Hit::Row(HIT_VIEW_ACT_BASE + idx),
            );
            hits.push(
                Rect::new(mx, y, merge.len() as u16, 1),
                Hit::Row(HIT_VIEW_ACT2_BASE + idx),
            );
            hits.push(
                Rect::new(area.x + 1, y, ax.saturating_sub(area.x + 2), 1),
                Hit::Row(HIT_VIEW_ROW_BASE + idx),
            );
        } else {
            hits.push(
                Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
                Hit::Row(HIT_VIEW_ROW_BASE + idx),
            );
        }
        y += 1;
    }
}
