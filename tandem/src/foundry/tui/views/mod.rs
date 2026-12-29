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

use super::theme::Palette;

pub const HIT_VIEW_FILTER_BASE: usize = 15_000;
pub const HIT_VIEW_ROW_BASE: usize = 15_100;
pub const HIT_VIEW_ACT_BASE: usize = 15_300;
pub const HIT_VIEW_ACT2_BASE: usize = 15_500;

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
