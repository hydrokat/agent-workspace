//! Queries view: ALL/PENDING/PROCESSING/RESOLVED filters, quick options, custom reply,
//! live PROCESSING progress bar, and resolved history. (No demo simulate button.)

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{
    HIT_VIEW_FILTER_BASE, HIT_VIEW_ROW_BASE, draw_options, fill_void, in_scope, option_rows,
};
use crate::foundry::store::models::{QuestionRecord, QuestionStatus};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::chat_pane::wrap;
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

/// Whether the user can still answer. An agent's suggested answer leaves a
/// question in progress, and the user's own answer settles it.
pub fn awaits_answer(question: &QuestionRecord) -> bool {
    matches!(
        question.status,
        QuestionStatus::Pending | QuestionStatus::Processing
    )
}

fn question_rows(question: &QuestionRecord, width: usize, room: usize) -> Vec<String> {
    let mut rows = wrap(&clean(&question.prompt), width);
    rows.truncate(room.max(1));
    rows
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
    let width = usize::from(area.width.saturating_sub(2));
    let selected = state.selected.min(items.len() - 1);
    let room = usize::from(max_rows.saturating_sub(y));
    let prompt = question_rows(items[selected], width, room.saturating_sub(2));
    let options = if awaits_answer(items[selected]) {
        option_rows(
            &items[selected].options,
            width,
            room.saturating_sub(prompt.len() + 1),
        )
    } else {
        Vec::new()
    };
    let height = |at: usize| match at {
        at if at == selected => {
            let progress = items[at].status == QuestionStatus::Processing;
            2 + prompt.len() + options.len() + usize::from(progress)
        }
        at if items[at].status == QuestionStatus::Processing => 4,
        at if items[at].status == QuestionStatus::Pending && !items[at].options.is_empty() => 4,
        _ => 3,
    };
    let mut first = selected;
    let mut used = height(selected);
    while first > 0 && used + height(first - 1) <= room {
        first -= 1;
        used += height(first);
    }
    for (idx, q) in items.iter().enumerate().skip(first) {
        if y + 2 > max_rows {
            break;
        }
        let is_sel = idx == selected;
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
        let top = y;
        buf.set_stringn(
            area.x + 1,
            y,
            &header,
            width,
            Style::default()
                .bg(bg)
                .fg(status_tag.1)
                .add_modifier(Modifier::BOLD),
        );
        y += 1;
        let rows = if is_sel {
            prompt.clone()
        } else {
            question_rows(q, width, 1)
        };
        for row in rows {
            buf.set_stringn(
                area.x + 1,
                y,
                &row,
                width,
                Style::default().bg(bg).fg(p.white),
            );
            y += 1;
        }
        hits.push(
            Rect::new(area.x + 1, top, area.width.saturating_sub(2), y - top),
            Hit::Row(HIT_VIEW_ROW_BASE + idx),
        );

        if q.status == QuestionStatus::Processing && y < max_rows {
            let pct = q.progress_pct as f32;
            let bar = format!(
                "{} {:.0}% — {}",
                ascii_bar(pct, 12),
                pct,
                clean(q.answer.as_deref().unwrap_or(""))
            );
            buf.set_stringn(
                area.x + 1,
                y,
                &bar,
                width,
                Style::default().bg(p.bg_void).fg(p.cyan),
            );
            y += 1;
        }
        if is_sel {
            y = draw_options(area, y, buf, &options, p, hits);
        } else if q.status == QuestionStatus::Pending && !q.options.is_empty() && y < max_rows {
            let more = format!("{} options: select to answer", q.options.len());
            buf.set_stringn(
                area.x + 1,
                y,
                &more,
                width,
                Style::default().bg(p.bg_void).fg(p.slate),
            );
            y += 1;
        }
        y += 1;
    }

    let input_y = area.bottom() - 1;
    let prompt_label = if state.typing_reply {
        format!("> REPLY: {}_", clean(state.reply_input))
    } else {
        "Press an option's number to answer · Enter/r type a reply · f filter".to_string()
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
