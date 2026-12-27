//! Queries view: ALL/PENDING/PROCESSING/RESOLVED filters, quick options, custom reply,
//! live PROCESSING progress bar, and resolved history. (No demo simulate button.)

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{HIT_VIEW_ACT_BASE, HIT_VIEW_FILTER_BASE, HIT_VIEW_ROW_BASE, fill_void, in_scope};
use crate::foundry::store::models::{QuestionRecord, QuestionStatus};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::telemetry::ascii_bar;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryFilter {
    All,
    Pending,
    Processing,
    Resolved,
}

impl QueryFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Pending, Self::Processing, Self::Resolved];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Pending => "PENDING",
            Self::Processing => "PROCESSING",
            Self::Resolved => "RESOLVED",
        }
    }
}

pub struct QueriesViewState<'a> {
    pub snapshot: &'a Snapshot,
    pub repo_scope: &'a str,
    pub filter: QueryFilter,
    pub selected: usize,
    pub reply_input: &'a str,
    pub typing_reply: bool,
    pub palette: &'a Palette,
}

pub fn filtered_queries<'a>(
    snapshot: &'a Snapshot,
    repo_scope: &str,
    filter: QueryFilter,
) -> Vec<&'a QuestionRecord> {
    let mut items: Vec<_> = snapshot
        .questions
        .values()
        .filter(|q| in_scope(repo_scope, q.repo_id.as_deref()))
        .filter(|q| match filter {
            QueryFilter::All => q.status != QuestionStatus::Answered,
            QueryFilter::Pending => q.status == QuestionStatus::Pending,
            QueryFilter::Processing => q.status == QuestionStatus::Processing,
            QueryFilter::Resolved => q.status == QuestionStatus::Answered,
        })
        .collect();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    items
}

pub fn render_queries(
    area: Rect,
    buf: &mut Buffer,
    state: &QueriesViewState<'_>,
    hits: &mut HitMap,
) {
    let p = state.palette;
    fill_void(area, buf, p);
    if area.height < 3 || area.width < 16 {
        return;
    }

    let mut x = area.x + 1;
    for (idx, f) in QueryFilter::ALL.into_iter().enumerate() {
        let label = format!("[{}]", f.label());
        let w = label.len() as u16;
        if x + w >= area.right() {
            break;
        }
        let style = if state.filter == f {
            Style::default()
                .bg(p.bg_elevated)
                .fg(p.amber)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(p.bg_void).fg(p.slate)
        };
        buf.set_stringn(x, area.y, &label, usize::from(w), style);
        hits.push(
            Rect::new(x, area.y, w, 1),
            Hit::Row(HIT_VIEW_FILTER_BASE + idx),
        );
        x = x.saturating_add(w + 1);
    }

    let items = filtered_queries(state.snapshot, state.repo_scope, state.filter);
    let mut y = area.y + 2;
    if items.is_empty() {
        buf.set_stringn(
            area.x + 1,
            y,
            "✓ No queries in current scope.",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.emerald),
        );
        return;
    }

    let max_rows = area.bottom().saturating_sub(2);
    for (idx, q) in items.iter().enumerate() {
        if y + 2 > max_rows {
            break;
        }
        let is_sel = idx == state.selected;
        let bg = if is_sel { p.bg_elevated } else { p.bg_panel };
        let status_tag = match q.status {
            QuestionStatus::Pending => ("PENDING", p.amber),
            QuestionStatus::Processing => ("PROCESSING", p.cyan),
            QuestionStatus::Answered => ("RESOLVED", p.emerald),
            QuestionStatus::Dismissed => ("DISMISSED", p.slate),
        };
        let header = format!(
            "{} [{}] {} {}",
            clean(&q.id),
            status_tag.0,
            q.repo_id.as_deref().unwrap_or("x-repo"),
            q.room_id.as_deref().unwrap_or("")
        );
        buf.set_stringn(
            area.x + 1,
            y,
            &header,
            usize::from(area.width.saturating_sub(2)),
            Style::default()
                .bg(bg)
                .fg(status_tag.1)
                .add_modifier(Modifier::BOLD),
        );
        hits.push(
            Rect::new(area.x + 1, y, area.width.saturating_sub(2), 2),
            Hit::Row(HIT_VIEW_ROW_BASE + idx),
        );
        y += 1;

        buf.set_stringn(
            area.x + 1,
            y,
            clean(&q.prompt),
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(bg).fg(p.white),
        );
        y += 1;

        if q.status == QuestionStatus::Processing && y < max_rows {
            let pct = q.progress_pct as f32;
            let bar = format!(
                "{} {:.0}% — {}",
                ascii_bar(pct, 12),
                pct,
                q.answer.as_deref().unwrap_or("")
            );
            buf.set_stringn(
                area.x + 1,
                y,
                &bar,
                usize::from(area.width.saturating_sub(2)),
                Style::default().bg(p.bg_void).fg(p.cyan),
            );
            y += 1;
        } else if q.status == QuestionStatus::Pending && !q.options.is_empty() && y < max_rows {
            let mut ox = area.x + 1;
            for (oidx, opt) in q.options.iter().take(3).enumerate() {
                let tag = format!("[{}: {}]", oidx + 1, clean(opt));
                let w = (tag.chars().count() as u16).min(area.right().saturating_sub(ox + 1));
                if w < 4 {
                    break;
                }
                buf.set_stringn(
                    ox,
                    y,
                    &tag,
                    usize::from(w),
                    Style::default().bg(p.bg_void).fg(p.cyan),
                );
                if oidx == 0 {
                    hits.push(Rect::new(ox, y, w, 1), Hit::Row(HIT_VIEW_ACT_BASE + idx));
                }
                ox = ox.saturating_add(w + 1);
            }
            y += 1;
        }
        y += 1;
    }

    let input_y = area.bottom() - 1;
    let prompt_label = if state.typing_reply {
        format!("> REPLY: {}_", clean(state.reply_input))
    } else {
        "Press Enter/r to reply · 1/2/3 pick quick option · f cycle filter".to_string()
    };
    let input_style = if state.typing_reply {
        Style::default()
            .bg(p.bg_header)
            .fg(p.cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(p.bg_panel).fg(p.slate)
    };
    buf.set_stringn(
        area.x + 1,
        input_y,
        &prompt_label,
        usize::from(area.width.saturating_sub(2)),
        input_style,
    );
}
