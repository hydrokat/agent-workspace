//! Pull Requests view: coordinated multi-repo merge sets and per-PR approve/merge actions.

use std::collections::{BTreeMap, BTreeSet};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{
    HIT_VIEW_ACT_BASE, HIT_VIEW_ACT2_BASE, HIT_VIEW_FILTER_BASE, HIT_VIEW_ROW_BASE, fill_void,
    in_scope,
};
use crate::foundry::orchestrator::pr_status::{PrStatus, badge};
use crate::foundry::store::models::{PrState, PullRequestRecord};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_PR_LINK_BASE: usize = 15_700;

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

pub struct PrsState<'a> {
    pub snapshot: &'a Snapshot,
    pub repo_scope: &'a str,
    /// What the forge last said about each request.
    pub statuses: &'a BTreeMap<String, PrStatus>,
    pub selected: usize,
}

pub fn render_prs(
    area: Rect,
    buf: &mut Buffer,
    state: &PrsState<'_>,
    p: &Palette,
    hits: &mut HitMap,
) {
    let PrsState {
        snapshot,
        repo_scope,
        statuses,
        selected,
    } = *state;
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

    let ascii = std::env::var("TANDEM_ASCII").is_ok_and(|v| v == "1");
    let link_arrow = if ascii { "->" } else { "↗" };
    for (idx, pr) in items.iter().enumerate() {
        if y >= area.bottom().saturating_sub(2) {
            break;
        }
        let bg = if idx == selected {
            p.bg_elevated
        } else {
            p.bg_panel
        };
        let link_label = format!("#{:<4}{link_arrow}", pr.pr_number);
        let max_link_w = area.width.saturating_sub(2);
        let link_w = (link_label.chars().count() as u16).min(max_link_w);
        let rest_x = area.x + 1 + link_w + 1;
        // What the forge last said says more than "Open".
        let now = statuses
            .get(&pr.id)
            .filter(|_| pr.state == PrState::Open)
            .map_or_else(|| format!("{:?}", pr.state), |status| badge(status, ascii));
        let line = format!(
            "{:<23} {:<7} {:<10} {:<7} {}",
            clean(&pr.head_branch).chars().take(22).collect::<String>(),
            clean(&pr.ci_status),
            clean(&pr.review_status),
            now,
            clean(pr.merge_set.as_deref().unwrap_or("—"))
        );
        buf.set_stringn(
            area.x + 1,
            y,
            &link_label,
            usize::from(link_w),
            Style::default()
                .bg(bg)
                .fg(p.cyan)
                .add_modifier(Modifier::UNDERLINED),
        );
        if link_w > 0 {
            hits.push(
                Rect::new(area.x + 1, y, link_w, 1),
                Hit::Row(HIT_PR_LINK_BASE + idx),
            );
        }
        if rest_x < area.right() {
            buf.set_stringn(
                rest_x,
                y,
                &line,
                usize::from(area.right().saturating_sub(rest_x).saturating_sub(1)),
                Style::default()
                    .bg(bg)
                    .fg(if idx == selected { p.amber } else { p.white }),
            );
        }
        if pr.state == PrState::Open && rest_x + 20 < area.right() {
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
            if ax > rest_x + 1 {
                hits.push(
                    Rect::new(rest_x, y, ax.saturating_sub(rest_x + 1), 1),
                    Hit::Row(HIT_VIEW_ROW_BASE + idx),
                );
            }
        } else if rest_x < area.right() {
            hits.push(
                Rect::new(rest_x, y, area.right().saturating_sub(rest_x + 1), 1),
                Hit::Row(HIT_VIEW_ROW_BASE + idx),
            );
        }
        y += 1;
    }

    if area.height >= 4 {
        let fy = area.bottom() - 1;
        buf.set_stringn(
            area.x + 1,
            fy,
            "Hotkeys: Up/Down select · o open in browser · a approve · click [MERGE] · Esc back",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
    }
}

#[cfg(test)]
mod pr_link_tests {
    use super::*;
    use crate::foundry::store::models::VcsProvider;
    use crate::foundry::tui::theme::ThemeName;

    #[test]
    fn pr_link_hitbox_is_distinct_from_row_select_hitbox() {
        let mut snap = Snapshot::default();
        snap.prs.insert(
            "pr-1".into(),
            PullRequestRecord {
                id: "pr-1".into(),
                task: None,
                provider: VcsProvider::Github,
                pr_number: 118,
                url: "https://github.com/org/repo/pull/118".into(),
                head_branch: "feature/foundry-ux".into(),
                head_sha: "a".repeat(40),
                ci_status: "PASS".into(),
                review_status: "PENDING".into(),
                staging_status: "PENDING".into(),
                state: PrState::Open,
                review_rounds: 0,
                open_review_issues: None,
                waiting_ci_since: None,
                title: None,
                author: None,
                repo_id: None,
                room_id: None,
                merge_set: None,
                merge_order: None,
                additions: 1,
                deletions: 0,
                diff_preview: None,
            },
        );
        let p = ThemeName::Foundry.palette();
        let area = Rect::new(0, 0, 100, 10);
        let mut buf = Buffer::empty(area);
        let mut hits = HitMap::default();
        let state = PrsState {
            snapshot: &snap,
            repo_scope: "ALL",
            statuses: &BTreeMap::new(),
            selected: 0,
        };
        render_prs(area, &mut buf, &state, &p, &mut hits);
        assert_eq!(hits.at(1, 2), Some(Hit::Row(HIT_PR_LINK_BASE)));
        assert_eq!(hits.at(12, 2), Some(Hit::Row(HIT_VIEW_ROW_BASE)));
    }
}
