//! Secondary Foundry TUI views: Queries, Sprints, Specs, Tasks, PRs, and Settings.

pub mod inbox;
pub mod prs;
pub mod queries;
pub mod settings_tab;
pub mod specs;
pub mod sprints;
pub mod tasks;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::chat_pane::wrap;
use super::theme::Palette;
use crate::factory::redact::{RedactContext, redact};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_VIEW_FILTER_BASE: usize = 15_000;
/// An option of the selected idea or question.
pub const HIT_VIEW_OPTION_BASE: usize = 15_900;
pub const HIT_VIEW_ROW_BASE: usize = 100_000;
pub const HIT_VIEW_ACT_BASE: usize = 200_000;
pub const HIT_VIEW_ACT2_BASE: usize = 300_000;

pub fn fill_void(area: Rect, buf: &mut Buffer, p: &Palette) {
    let style = Style::default().bg(p.bg_void).fg(p.white);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].set_symbol(" ").set_style(style);
        }
    }
}

pub fn in_scope(repo_scope: &str, repo_id: Option<&str>) -> bool {
    repo_scope == "ALL" || repo_id.is_none_or(|r| r == repo_scope)
}

/// The first list row to draw so that the selected one is among `rows` rows.
pub fn first_row(selected: usize, len: usize, rows: u16) -> usize {
    (selected.min(len.saturating_sub(1)) + 1).saturating_sub(usize::from(rows).max(1))
}

/// `(option index, text)` rows for a numbered list, wrapped when `room` allows
/// it and cut to one row each when it does not.
pub fn option_rows(options: &[String], width: usize, room: usize) -> Vec<(usize, String)> {
    let ctx = RedactContext::from_env();
    let lists: Vec<Vec<String>> = options
        .iter()
        .take(9)
        .enumerate()
        .map(|(at, option)| {
            let text = redact(&clean(option), &ctx)
                .into_string()
                .replace('\n', " ");
            wrap(&text, width.saturating_sub(4))
                .into_iter()
                .enumerate()
                .map(|(row, line)| match row {
                    0 => format!("[{}] {line}", at + 1),
                    _ => format!("    {line}"),
                })
                .collect()
        })
        .collect();
    let keep = if lists.iter().map(Vec::len).sum::<usize>() > room {
        1
    } else {
        usize::MAX
    };
    lists
        .into_iter()
        .enumerate()
        .flat_map(|(at, rows)| rows.into_iter().take(keep).map(move |row| (at, row)))
        .take(room)
        .collect()
}

/// Draws [`option_rows`] from `y` on, each row clickable, and returns the next free row.
pub fn draw_options(
    area: Rect,
    y: u16,
    buf: &mut Buffer,
    rows: &[(usize, String)],
    p: &Palette,
    hits: &mut HitMap,
) -> u16 {
    let width = area.width.saturating_sub(2);
    let mut at = y;
    for (index, row) in rows {
        if at >= area.bottom() {
            break;
        }
        buf.set_stringn(
            area.x + 1,
            at,
            row,
            usize::from(width),
            Style::default().bg(p.bg_void).fg(p.cyan),
        );
        hits.push(
            Rect::new(area.x + 1, at, width, 1),
            Hit::Row(HIT_VIEW_OPTION_BASE + index),
        );
        at += 1;
    }
    at
}

/// Draws the key hints of a list on its last row.
pub fn list_hint(area: Rect, buf: &mut Buffer, hint: &str, p: &Palette) {
    buf.set_stringn(
        area.x + 1,
        area.bottom() - 1,
        hint,
        usize::from(area.width.saturating_sub(2)),
        Style::default().bg(p.bg_panel).fg(p.slate),
    );
}
