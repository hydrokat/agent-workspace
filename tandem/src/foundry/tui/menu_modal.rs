use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::theme::Palette;
use super::topbar::FoundryTab;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_MENU_ITEM_BASE: usize = 11_300;

pub const MENU_ITEMS: [FoundryTab; 8] = [
    FoundryTab::Fortress,
    FoundryTab::Inbox,
    FoundryTab::Queries,
    FoundryTab::Sprints,
    FoundryTab::Specs,
    FoundryTab::Tasks,
    FoundryTab::Prs,
    FoundryTab::Settings,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    None,
    Close,
    Select(FoundryTab),
}

#[derive(Debug, Clone)]
pub struct MenuModal {
    selected: usize,
    inbox_count: usize,
    pending_queries: usize,
    processing_queries: usize,
    open_prs: usize,
    last_bounds: Rect,
}

impl MenuModal {
    pub fn new(
        active_tab: FoundryTab,
        pending_queries: usize,
        processing_queries: usize,
        open_prs: usize,
    ) -> Self {
        Self::with_inbox(active_tab, 0, pending_queries, processing_queries, open_prs)
    }

    pub fn with_inbox(
        active_tab: FoundryTab,
        inbox_count: usize,
        pending_queries: usize,
        processing_queries: usize,
        open_prs: usize,
    ) -> Self {
        let selected = MENU_ITEMS
            .iter()
            .position(|t| *t == active_tab)
            .unwrap_or(0);
        Self {
            selected,
            inbox_count,
            pending_queries,
            processing_queries,
            open_prs,
            last_bounds: Rect::default(),
        }
    }

    pub fn selected_tab(&self) -> FoundryTab {
        MENU_ITEMS[self.selected.min(MENU_ITEMS.len() - 1)]
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> MenuAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('m') | KeyCode::Char('M') => MenuAction::Close,
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                MenuAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(MENU_ITEMS.len() - 1);
                MenuAction::None
            }
            KeyCode::Enter | KeyCode::Char(' ') => MenuAction::Select(self.selected_tab()),
            KeyCode::Char(',') => MenuAction::Select(FoundryTab::Settings),
            KeyCode::Char('i') | KeyCode::Char('I') => MenuAction::Select(FoundryTab::Inbox),
            KeyCode::Char(d @ '1'..='7') => {
                FoundryTab::from_digit(d).map_or(MenuAction::None, MenuAction::Select)
            }
            _ => MenuAction::None,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent, hits: &HitMap) -> MenuAction {
        let MouseEventKind::Down(MouseButton::Left) = mouse.kind else {
            return MenuAction::None;
        };
        if let Some(Hit::Row(id)) = hits.at(mouse.column, mouse.row)
            && (HIT_MENU_ITEM_BASE..HIT_MENU_ITEM_BASE + MENU_ITEMS.len()).contains(&id)
        {
            return MenuAction::Select(MENU_ITEMS[id - HIT_MENU_ITEM_BASE]);
        }
        let b = self.last_bounds;
        let inside = mouse.column >= b.x
            && mouse.column < b.right()
            && mouse.row >= b.y
            && mouse.row < b.bottom();
        if !inside {
            MenuAction::Close
        } else {
            MenuAction::None
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, p: &Palette, hits: &mut HitMap) {
        if area.width < 12 || area.height < 6 {
            self.last_bounds = Rect::default();
            return;
        }
        let desired_w = 50u16.min(area.width.saturating_sub(2));
        let desired_h = (MENU_ITEMS.len() as u16 + 4).min(area.height.saturating_sub(2));
        let x = area.x + (area.width.saturating_sub(desired_w)) / 2;
        let y = area.y + (area.height.saturating_sub(desired_h)) / 2;
        let bounds = Rect::new(x, y, desired_w, desired_h);
        self.last_bounds = bounds;

        Clear.render(bounds, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().bg(p.bg_panel).fg(p.amber))
            .style(Style::default().bg(p.bg_panel).fg(p.white))
            .title(" FOUNDRY NAVIGATION ");
        let inner = block.inner(bounds);
        block.render(bounds, buf);

        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let query_total = self.pending_queries + self.processing_queries;
        let footer_reserved = u16::from(inner.height >= 2);
        let row_limit = inner.height.saturating_sub(footer_reserved) as usize;

        for (idx, tab) in MENU_ITEMS.into_iter().take(row_limit).enumerate() {
            let ry = inner.y + idx as u16;
            let is_sel = idx == self.selected;
            let bg = if is_sel { p.bg_elevated } else { p.bg_panel };
            let fg = if is_sel { p.amber } else { p.white };
            let cursor = if is_sel { ">" } else { " " };
            let hotkey = match tab {
                FoundryTab::Fortress => "1",
                FoundryTab::Inbox => "I",
                FoundryTab::Queries => "2",
                FoundryTab::Sprints => "3",
                FoundryTab::Specs => "4",
                FoundryTab::Tasks => "5",
                FoundryTab::Prs => "6",
                FoundryTab::Settings => ",",
            };
            let badge = match tab {
                FoundryTab::Inbox if self.inbox_count > 0 => format!("({})", self.inbox_count),
                FoundryTab::Queries if query_total > 0 => format!("({query_total})"),
                FoundryTab::Prs if self.open_prs > 0 => format!("({} open)", self.open_prs),
                _ => String::new(),
            };
            let desc = match tab {
                FoundryTab::Fortress => "6-Room Multi-Repo Floor",
                FoundryTab::Inbox => "Ideas & Feasibility",
                FoundryTab::Queries => "Agent Queries",
                FoundryTab::Sprints => "Multi-Repo Sprints",
                FoundryTab::Specs => "Engineering Specs",
                FoundryTab::Tasks => "Factory Tasks",
                FoundryTab::Prs => "Pull Requests",
                FoundryTab::Settings => "Themes, Repos & System",
            };
            let label = if badge.is_empty() {
                format!("{cursor} [{hotkey}] {:<9} {desc}", tab.as_str())
            } else {
                format!("{cursor} [{hotkey}] {:<9} {desc} {badge}", tab.as_str())
            };
            let fill = Style::default().bg(bg).fg(fg);
            for cx in inner.x..inner.right() {
                buf[(cx, ry)].set_symbol(" ").set_style(fill);
            }
            buf.set_stringn(
                inner.x,
                ry,
                &label,
                usize::from(inner.width),
                if is_sel {
                    fill.add_modifier(Modifier::BOLD)
                } else {
                    fill
                },
            );
            hits.push(
                Rect::new(inner.x, ry, inner.width, 1),
                Hit::Row(HIT_MENU_ITEM_BASE + idx),
            );
        }

        if footer_reserved == 1 {
            let fy = inner.bottom() - 1;
            let hint = "Up/Down or 1-6 select · Enter open · Esc close";
            buf.set_stringn(
                inner.x,
                fy,
                hint,
                usize::from(inner.width),
                Style::default().bg(p.bg_panel).fg(p.slate),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foundry::tui::theme::ThemeName;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn menu_modal_keyboard_navigation_and_hotkeys() {
        let mut modal = MenuModal::new(FoundryTab::Fortress, 2, 1, 3);
        assert_eq!(modal.selected_tab(), FoundryTab::Fortress);
        assert_eq!(modal.handle_key(key(KeyCode::Down)), MenuAction::None);
        assert_eq!(modal.selected_tab(), FoundryTab::Inbox);
        assert_eq!(modal.handle_key(key(KeyCode::Down)), MenuAction::None);
        assert_eq!(modal.selected_tab(), FoundryTab::Queries);
        assert_eq!(
            modal.handle_key(key(KeyCode::Enter)),
            MenuAction::Select(FoundryTab::Queries)
        );
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('i'))),
            MenuAction::Select(FoundryTab::Inbox)
        );
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('6'))),
            MenuAction::Select(FoundryTab::Prs)
        );
        assert_eq!(
            modal.handle_key(key(KeyCode::Char(','))),
            MenuAction::Select(FoundryTab::Settings)
        );
        assert_eq!(modal.handle_key(key(KeyCode::Esc)), MenuAction::Close);
        assert_eq!(modal.handle_key(key(KeyCode::Char('m'))), MenuAction::Close);
    }

    #[test]
    fn menu_modal_renders_badges_and_clamps_tiny_viewports() {
        let palette = ThemeName::Foundry.palette();
        let mut modal = MenuModal::new(FoundryTab::Fortress, 2, 0, 4);
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut hits = HitMap::default();
        modal.render(area, &mut buf, &palette, &mut hits);
        let text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("FOUNDRY NAVIGATION"));
        assert!(text.contains("[2] QUERIES"));
        assert!(text.contains("(2)"));
        assert!(text.contains("(4 open)"));

        let click_outside = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(modal.handle_mouse(click_outside, &hits), MenuAction::Close);

        for (w, h) in [(0, 0), (10, 4), (30, 10)] {
            let tiny = Rect::new(0, 0, w, h);
            let mut tbuf = Buffer::empty(tiny);
            let mut thits = HitMap::default();
            modal.render(tiny, &mut tbuf, &palette, &mut thits);
        }
    }
}
