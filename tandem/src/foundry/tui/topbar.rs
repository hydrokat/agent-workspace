//! Topbar for the Foundry TUI: brand title, REPO scope selector, tabs, run/pause, settings.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const TOPBAR_ROWS: u16 = 2;

pub const HIT_REPO_SCOPE: usize = 11_000;
pub const HIT_TAB_BASE: usize = 11_100;
pub const HIT_MENU_BUTTON: usize = 11_150;
pub const HIT_RUN_PAUSE: usize = 11_200;
pub const HIT_SETTINGS: usize = 11_201;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundryTab {
    Fortress,
    Inbox,
    Queries,
    Sprints,
    Specs,
    Tasks,
    Prs,
    Settings,
}

impl FoundryTab {
    pub const NAV: [FoundryTab; 6] = [
        Self::Fortress,
        Self::Queries,
        Self::Sprints,
        Self::Specs,
        Self::Tasks,
        Self::Prs,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fortress => "FORTRESS",
            Self::Inbox => "INBOX",
            Self::Queries => "QUERIES",
            Self::Sprints => "SPRINTS",
            Self::Specs => "SPECS",
            Self::Tasks => "TASKS",
            Self::Prs => "PRS",
            Self::Settings => "SETTINGS",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "FORTRESS" => Some(Self::Fortress),
            "INBOX" => Some(Self::Inbox),
            "QUERIES" => Some(Self::Queries),
            "SPRINTS" => Some(Self::Sprints),
            "SPECS" => Some(Self::Specs),
            "TASKS" => Some(Self::Tasks),
            "PRS" => Some(Self::Prs),
            "SETTINGS" => Some(Self::Settings),
            _ => None,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Fortress => "FOUNDRY FLOOR // 6-ROOM MULTI-REPO FACTORY",
            Self::Inbox => "IDEAS INBOX // INTAKE, COMMENTS & TRIAGE",
            Self::Queries => "AGENT QUERIES // USER DECISION QUEUE",
            Self::Sprints => "MULTI-REPO SPRINTS // BURNDOWN & ROOM WORKLOAD",
            Self::Specs => "ENGINEERING SPECS // REQUIREMENTS",
            Self::Tasks => "FACTORY TASKS // SPEC, REPO & ROOM BOUND",
            Self::Prs => "PULL REQUESTS // COORDINATED MERGE SETS",
            Self::Settings => "SYSTEM SETTINGS // THEMES, REPOS & AUTOMATION",
        }
    }

    pub const fn nav_label(self) -> &'static str {
        match self {
            Self::Fortress => "[1] FORTRESS",
            Self::Inbox => "[I] INBOX",
            Self::Queries => "[2] QUERIES",
            Self::Sprints => "[3] SPRINTS",
            Self::Specs => "[4] SPECS",
            Self::Tasks => "[5] TASKS",
            Self::Prs => "[6] PRS",
            Self::Settings => "[⚙ SETTINGS]",
        }
    }

    pub fn from_digit(ch: char) -> Option<Self> {
        match ch {
            '1' => Some(Self::Fortress),
            '2' => Some(Self::Queries),
            '3' => Some(Self::Sprints),
            '4' => Some(Self::Specs),
            '5' => Some(Self::Tasks),
            '6' => Some(Self::Prs),
            '7' => Some(Self::Inbox),
            _ => None,
        }
    }
}

pub struct TopbarState<'a> {
    pub active_tab: FoundryTab,
    pub repo_scope: &'a str,
    pub repo_count: usize,
    pub pending_queries: usize,
    pub processing_queries: usize,
    pub running: bool,
    pub palette: &'a Palette,
    pub focused: bool,
}

pub fn render_topbar(area: Rect, buf: &mut Buffer, state: &TopbarState<'_>, hits: &mut HitMap) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let p = state.palette;
    let bar_style = Style::default().bg(p.bg_header).fg(p.white);
    for x in area.x..area.right() {
        buf[(x, area.y)].set_symbol(" ").set_style(bar_style);
    }

    let mut x = area.x + 1;
    let ascii = std::env::var("TANDEM_ASCII").is_ok_and(|v| v == "1");
    let wide = area.width >= 96;
    let brand = if wide {
        "╔═ FOUNDRY ═╗"
    } else {
        "FOUNDRY"
    };
    buf.set_stringn(
        x,
        area.y,
        brand,
        usize::from(area.right().saturating_sub(x)),
        Style::default()
            .bg(p.bg_header)
            .fg(p.amber)
            .add_modifier(Modifier::BOLD),
    );
    x = x.saturating_add(brand.chars().count() as u16 + 1);

    let total_queries = state.pending_queries + state.processing_queries;
    let menu_label = if ascii {
        if total_queries > 0 {
            format!("[= MENU ({total_queries})]")
        } else {
            "[= MENU]".to_string()
        }
    } else if total_queries > 0 {
        format!("[☰ MENU ({total_queries})]")
    } else {
        "[☰ MENU]".to_string()
    };
    let menu_w = menu_label.chars().count() as u16;
    if x + menu_w < area.right() {
        let mut menu_style = Style::default()
            .bg(p.bg_elevated)
            .fg(if state.pending_queries > 0 {
                p.amber
            } else {
                p.cyan
            })
            .add_modifier(Modifier::BOLD);
        if state.focused {
            menu_style = menu_style.add_modifier(Modifier::UNDERLINED);
        }
        buf.set_stringn(x, area.y, &menu_label, usize::from(menu_w), menu_style);
        hits.push(Rect::new(x, area.y, menu_w, 1), Hit::Row(HIT_MENU_BUTTON));
        x = x.saturating_add(menu_w + 1);
    }

    let right_settings = if wide {
        if ascii {
            "[SETTINGS]"
        } else {
            "[⚙ SETTINGS]"
        }
    } else if ascii {
        "[CFG]"
    } else {
        "[⚙]"
    };
    let right_run = if wide {
        if state.running {
            "[RUNNING]"
        } else {
            "[PAUSED]"
        }
    } else if state.running {
        "[RUN]"
    } else {
        "[HOLD]"
    };
    let settings_w = right_settings.chars().count() as u16;
    let run_w = right_run.chars().count() as u16;
    let right_reserve = settings_w + run_w + 3;
    let nav_limit = area.right().saturating_sub(right_reserve);

    let crumb = format!("· {}", state.active_tab.as_str());
    let crumb_w = crumb.chars().count() as u16;
    if x + crumb_w <= nav_limit {
        buf.set_stringn(
            x,
            area.y,
            &crumb,
            usize::from(crumb_w),
            Style::default()
                .bg(p.bg_header)
                .fg(p.amber)
                .add_modifier(Modifier::BOLD),
        );
        x = x.saturating_add(crumb_w + 2);
    }

    let scoped = state.repo_scope != "ALL";
    let scope_text = if scoped {
        format!("[REPO: {}]", clean(state.repo_scope))
    } else if wide {
        format!("[REPO: ALL ({})]", state.repo_count)
    } else {
        format!("[ALL:{}]", state.repo_count)
    };
    let scope_w = scope_text.chars().count() as u16;
    if x + scope_w <= nav_limit {
        let scope_style = if scoped {
            Style::default()
                .bg(p.bg_void)
                .fg(p.cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(p.bg_void).fg(p.slate)
        };
        buf.set_stringn(x, area.y, &scope_text, usize::from(scope_w), scope_style);
        hits.push(Rect::new(x, area.y, scope_w, 1), Hit::Row(HIT_REPO_SCOPE));
    }

    if area.right() > settings_w + 1 {
        let sx = area.right() - settings_w - 1;
        let style = if state.active_tab == FoundryTab::Settings {
            Style::default()
                .bg(p.bg_void)
                .fg(p.cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(p.bg_header).fg(p.cyan)
        };
        buf.set_stringn(sx, area.y, right_settings, usize::from(settings_w), style);
        hits.push(Rect::new(sx, area.y, settings_w, 1), Hit::Row(HIT_SETTINGS));

        if sx > run_w + 1 {
            let rx = sx - run_w - 1;
            let run_style = if state.running {
                Style::default()
                    .bg(p.bg_void)
                    .fg(p.emerald)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .bg(p.bg_void)
                    .fg(p.amber)
                    .add_modifier(Modifier::BOLD)
            };
            buf.set_stringn(rx, area.y, right_run, usize::from(run_w), run_style);
            hits.push(Rect::new(rx, area.y, run_w, 1), Hit::Row(HIT_RUN_PAUSE));
        }
    }

    if area.height >= 2 {
        let sep_style = Style::default().bg(p.bg_header).fg(p.border_mid);
        for bx in area.x..area.right() {
            buf[(bx, area.y + 1)].set_symbol("─").set_style(sep_style);
        }
    }
}
