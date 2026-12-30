//! Ideas Inbox view: status filters, list of ideas, inline create/edit/comment forms,
//! retry assessment trigger, and CONFIRM-gated delete button.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{
    HIT_VIEW_FILTER_BASE, HIT_VIEW_ROW_BASE, draw_options, fill_void, first_row, option_rows,
};
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::orchestrator::intake::label;
use crate::foundry::store::models::{IdeaRecord, IdeaStatus};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::chat_pane::wrap;
use crate::foundry::tui::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_INBOX_NEW: usize = 15_800;
pub const HIT_INBOX_EDIT: usize = 15_801;
pub const HIT_INBOX_COMMENT: usize = 15_802;
pub const HIT_INBOX_RETRY: usize = 15_803;
pub const HIT_INBOX_DELETE: usize = 15_804;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdeaFilter {
    All,
    Inbox,
    Assessing,
    Assessed,
    Chosen,
    Rejected,
}

impl IdeaFilter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Inbox,
        Self::Assessing,
        Self::Assessed,
        Self::Chosen,
        Self::Rejected,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Inbox => "INBOX",
            Self::Assessing => "ASSESSING",
            Self::Assessed => "ASSESSED",
            Self::Chosen => "CHOSEN",
            Self::Rejected => "REJECTED",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    fn matches(self, status: IdeaStatus) -> bool {
        match self {
            Self::All => true,
            Self::Inbox => status == IdeaStatus::Inbox,
            Self::Assessing => status == IdeaStatus::Assessing,
            Self::Assessed => status == IdeaStatus::Assessed,
            Self::Chosen => status == IdeaStatus::Chosen,
            Self::Rejected => status == IdeaStatus::Rejected,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxInputMode {
    NewTitle,
    NewText,
    EditTitle(String),
    EditText(String),
    Comment(String),
}

pub struct InboxViewState<'a> {
    pub snapshot: &'a Snapshot,
    pub filter: IdeaFilter,
    pub selected: usize,
    pub input_mode: Option<&'a InboxInputMode>,
    pub title_input: &'a str,
    pub text_input: &'a str,
    pub confirm_delete: bool,
    pub confirm_target: Option<&'a str>,
    pub confirm_input: &'a str,
    pub show_inline_detail: bool,
    /// The picked direction waiting for Enter: the idea's id and the option.
    pub pending_choice: Option<(&'a str, &'a str)>,
    pub palette: &'a Palette,
}

pub fn idea_num(id: &str) -> u32 {
    id.strip_prefix("idea-")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
}

pub fn filtered_ideas(snapshot: &Snapshot, filter: IdeaFilter) -> Vec<&IdeaRecord> {
    let mut items: Vec<_> = snapshot
        .ideas
        .values()
        .filter(|idea| filter.matches(idea.status))
        .collect();
    items.sort_by(|a, b| idea_num(&b.id).cmp(&idea_num(&a.id)).then(b.id.cmp(&a.id)));
    items
}

pub fn inbox_badge_count(snapshot: &Snapshot) -> usize {
    snapshot
        .ideas
        .values()
        .filter(|i| {
            matches!(
                i.status,
                IdeaStatus::Inbox | IdeaStatus::Assessing | IdeaStatus::Assessed
            )
        })
        .count()
}

/// The idea at `selected`, when it waits for the user to choose a direction.
pub fn idea_to_choose(
    snapshot: &Snapshot,
    filter: IdeaFilter,
    selected: usize,
) -> Option<&IdeaRecord> {
    filtered_ideas(snapshot, filter)
        .get(selected)
        .copied()
        .filter(|idea| idea.status == IdeaStatus::Assessed && !idea.options.is_empty())
}

pub fn render_inbox(area: Rect, buf: &mut Buffer, state: &InboxViewState<'_>, hits: &mut HitMap) {
    let p = state.palette;
    fill_void(area, buf, p);
    if area.height < 4 || area.width < 20 {
        return;
    }
    let ctx = RedactContext::from_env();

    let mut x = area.x + 1;
    for (idx, f) in IdeaFilter::ALL.into_iter().enumerate() {
        let tag = format!("[{}]", f.label());
        let w = tag.len() as u16;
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
        buf.set_stringn(x, area.y, &tag, usize::from(w), style);
        hits.push(
            Rect::new(x, area.y, w, 1),
            Hit::Row(HIT_VIEW_FILTER_BASE + idx),
        );
        x = x.saturating_add(w + 1);
    }

    let items = filtered_ideas(state.snapshot, state.filter);
    let bottom_reserved = if state.confirm_delete || state.input_mode.is_some() {
        3
    } else {
        2
    };
    let list_bottom = area.bottom().saturating_sub(bottom_reserved);
    let mut y = area.y + 2;

    if items.is_empty() {
        let msg = if state.snapshot.ideas.is_empty() {
            "No ideas yet — press n or run /idea <text>."
        } else {
            "No ideas match current filter."
        };
        buf.set_stringn(
            area.x + 1,
            y,
            msg,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
    } else {
        let width = usize::from(area.width.saturating_sub(2)).max(8);
        let rows = usize::from(list_bottom.saturating_sub(y));
        let choosing = idea_to_choose(state.snapshot, state.filter, state.selected);
        let options = choosing
            .map(|idea| option_rows(&idea.options, width, rows.saturating_sub(3)))
            .unwrap_or_default();
        let detail_reserve = if choosing.is_some() {
            (options.len() + 2) as u16
        } else if state.show_inline_detail && list_bottom > y + 4 {
            ((list_bottom - y) / 2).min(6)
        } else {
            0
        };
        let row_limit = list_bottom.saturating_sub(detail_reserve);
        let first = first_row(state.selected, items.len(), row_limit.saturating_sub(y));
        for (idx, idea) in items.iter().enumerate().skip(first) {
            if y >= row_limit {
                break;
            }
            let is_sel = idx == state.selected;
            let bg = if is_sel { p.bg_elevated } else { p.bg_panel };
            let status_color = match idea.status {
                IdeaStatus::Inbox => p.amber,
                IdeaStatus::Assessing => p.cyan,
                IdeaStatus::Assessed => p.emerald,
                IdeaStatus::Chosen => p.emerald,
                IdeaStatus::Rejected => p.crimson,
            };
            let status_text = format!("{:?}", idea.status).to_ascii_uppercase();
            let cmt = idea.comments.len();
            let title = redact(&clean(&idea.title), &ctx).into_string();
            let prefix = if is_sel { ">" } else { " " };
            let line = format!(
                "{prefix} {:<4} [{status_text:<9}] {title} ({cmt} cmt)",
                label(&idea.id)
            );
            let style = Style::default()
                .bg(bg)
                .fg(if is_sel { p.white } else { status_color });
            buf.set_stringn(
                area.x + 1,
                y,
                &line,
                usize::from(area.width.saturating_sub(2)),
                if is_sel {
                    style.add_modifier(Modifier::BOLD)
                } else {
                    style
                },
            );
            hits.push(
                Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
                Hit::Row(HIT_VIEW_ROW_BASE + idx),
            );
            y += 1;
        }

        if let Some(idea) = choosing {
            let mut head = format!("{} CHOOSE A DIRECTION", label(&idea.id));
            for part in [&idea.verdict, &idea.effort].into_iter().flatten() {
                head.push_str(&format!(" · {}", redact(&clean(part), &ctx).into_string()));
            }
            let head_y = row_limit + 1;
            buf.set_stringn(
                area.x + 1,
                head_y,
                &head,
                width,
                Style::default()
                    .bg(p.bg_void)
                    .fg(p.amber)
                    .add_modifier(Modifier::BOLD),
            );
            draw_options(area, head_y + 1, buf, &options, p, hits);
        } else if detail_reserve > 0
            && let Some(sel) = items.get(state.selected)
        {
            let safe_text = redact(&clean(&sel.text), &ctx).into_string();
            for (dy, line) in (row_limit + 1..).zip(wrap(&safe_text, width)) {
                if dy >= list_bottom {
                    break;
                }
                buf.set_stringn(
                    area.x + 1,
                    dy,
                    &line,
                    width,
                    Style::default().bg(p.bg_void).fg(p.slate),
                );
            }
        }
    }

    let action_y = area.bottom().saturating_sub(bottom_reserved);
    let mut bx = area.x + 1;
    let buttons = [
        ("[+ NEW (n)]", p.emerald, HIT_INBOX_NEW),
        ("[EDIT (e)]", p.cyan, HIT_INBOX_EDIT),
        ("[COMMENT (c)]", p.cyan, HIT_INBOX_COMMENT),
        ("[RETRY (r)]", p.amber, HIT_INBOX_RETRY),
        ("[DELETE (d)]", p.crimson, HIT_INBOX_DELETE),
    ];
    for (tag, color, hit_id) in buttons {
        let w = tag.chars().count() as u16;
        if bx + w >= area.right() {
            break;
        }
        buf.set_stringn(
            bx,
            action_y,
            tag,
            usize::from(w),
            Style::default()
                .bg(p.bg_elevated)
                .fg(color)
                .add_modifier(Modifier::BOLD),
        );
        hits.push(Rect::new(bx, action_y, w, 1), Hit::Row(hit_id));
        bx = bx.saturating_add(w + 1);
    }

    let prompt_y = action_y + 1;
    if prompt_y >= area.bottom() {
        return;
    }
    if state.confirm_delete {
        let target_label = state
            .confirm_target
            .map(clean)
            .unwrap_or_else(|| "selected idea".to_string());
        let msg = format!(
            "Type CONFIRM to delete {target_label}: {}_ (Esc cancels)",
            clean(state.confirm_input)
        );
        buf.set_stringn(
            area.x + 1,
            prompt_y,
            &msg,
            usize::from(area.width.saturating_sub(2)),
            Style::default()
                .bg(p.bg_header)
                .fg(p.crimson)
                .add_modifier(Modifier::BOLD),
        );
        return;
    }
    if let Some((idea, option)) = state.pending_choice {
        let end = "? Enter yes · Esc no";
        let start = format!("> Choose for {}: ", label(idea));
        let room = usize::from(area.width.saturating_sub(2))
            .saturating_sub(start.chars().count() + end.chars().count());
        let option = redact(&clean(option), &ctx).into_string();
        let shown: String = if option.chars().count() > room {
            option
                .chars()
                .take(room.saturating_sub(1))
                .chain(['…'])
                .collect()
        } else {
            option
        };
        buf.set_stringn(
            area.x + 1,
            prompt_y,
            format!("{start}{shown}{end}"),
            usize::from(area.width.saturating_sub(2)),
            Style::default()
                .bg(p.bg_header)
                .fg(p.amber)
                .add_modifier(Modifier::BOLD),
        );
        return;
    }
    let to_choose = idea_to_choose(state.snapshot, state.filter, state.selected).is_some();
    let prompt = match state.input_mode {
        None if to_choose => {
            "Press an option's number, or click it, to choose a direction · Enter open · r retry"
                .to_string()
        }
        Some(InboxInputMode::NewTitle) => {
            format!(
                "> NEW TITLE: {}_ (Enter next · Esc cancel)",
                clean(state.title_input)
            )
        }
        Some(InboxInputMode::NewText) => {
            format!(
                "> NEW TEXT: {}_ (Enter save · Esc cancel)",
                clean(state.text_input)
            )
        }
        Some(InboxInputMode::EditTitle(id)) => {
            format!(
                "> EDIT TITLE ({}): {}_ (Enter next · Esc cancel)",
                clean(id),
                clean(state.title_input)
            )
        }
        Some(InboxInputMode::EditText(id)) => {
            format!(
                "> EDIT TEXT ({}): {}_ (Enter save · Esc cancel)",
                clean(id),
                clean(state.text_input)
            )
        }
        Some(InboxInputMode::Comment(id)) => {
            format!(
                "> COMMENT ({}): {}_ (Enter post · Esc cancel)",
                clean(id),
                clean(state.text_input)
            )
        }
        None => "Enter open · j/k select · f filter · n new · e edit · c comment · r retry · d delete (CONFIRM)"
            .to_string(),
    };
    buf.set_stringn(
        area.x + 1,
        prompt_y,
        &prompt,
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(if state.input_mode.is_some() {
                p.bg_header
            } else {
                p.bg_panel
            })
            .fg(if state.input_mode.is_some() {
                p.cyan
            } else {
                p.slate
            }),
    );
}
