//! 6-room Foundry floor map: FORGE, WORKSHOP, ARCHIVES, TAVERN, DEPOT, BASTION
//! connected by the central X-Repo Sync Corridor with animated packets, trails, bubbles,
//! and repo-scope dimming.

use std::collections::BTreeMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::foundry::store::models::{AgentSlot, SlotStatus};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::theme::{Palette, parse_hex_color};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_ROOM_BASE: usize = 14_000;
pub const HIT_FLOOR_AGENT_BASE: usize = 14_100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundryRoom {
    Forge,
    Workshop,
    Archives,
    Tavern,
    Depot,
    Bastion,
}

impl FoundryRoom {
    pub const ALL: [FoundryRoom; 6] = [
        Self::Forge,
        Self::Workshop,
        Self::Archives,
        Self::Tavern,
        Self::Depot,
        Self::Bastion,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Forge => "FORGE",
            Self::Workshop => "WORKSHOP",
            Self::Archives => "ARCHIVES",
            Self::Tavern => "TAVERN",
            Self::Depot => "DEPOT",
            Self::Bastion => "BASTION",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Forge => "backend · infra",
            Self::Workshop => "ui/ux · proto",
            Self::Archives => "research · docs",
            Self::Tavern => "standups · sync",
            Self::Depot => "demos · staging",
            Self::Bastion => "war room · sec",
        }
    }

    pub fn from_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "FORGE" => Some(Self::Forge),
            "WORKSHOP" => Some(Self::Workshop),
            "ARCHIVES" => Some(Self::Archives),
            "TAVERN" => Some(Self::Tavern),
            "DEPOT" => Some(Self::Depot),
            "BASTION" => Some(Self::Bastion),
            _ => None,
        }
    }

    pub fn accent(self, p: &Palette) -> Color {
        match self {
            Self::Forge => p.amber,
            Self::Workshop => p.cyan,
            Self::Archives => p.magenta,
            Self::Tavern => p.yellow,
            Self::Depot => p.emerald,
            Self::Bastion => p.crimson,
        }
    }
}

pub struct Floor6State<'a> {
    pub snapshot: &'a Snapshot,
    pub repo_scope: &'a str,
    pub selected_room: Option<FoundryRoom>,
    pub selected_agent: Option<u32>,
    pub show_bubbles: bool,
    pub show_trails: bool,
    pub show_packets: bool,
    pub tick: u64,
    pub palette: &'a Palette,
    pub focused: bool,
}

fn room_for_slot(slot: &AgentSlot) -> FoundryRoom {
    if let Some(room) = FoundryRoom::from_id(&slot.room) {
        return room;
    }
    match slot.tech_role.as_str() {
        "planner" => FoundryRoom::Archives,
        "reviewer" | "security" | "hotfixer" => FoundryRoom::Bastion,
        "integrator" => FoundryRoom::Depot,
        "frontend" | "designer" => FoundryRoom::Workshop,
        "orchestrator" => FoundryRoom::Tavern,
        _ => FoundryRoom::Forge,
    }
}

pub fn render_floor6(area: Rect, buf: &mut Buffer, state: &Floor6State<'_>, hits: &mut HitMap) {
    let p = state.palette;
    let void_style = Style::default().bg(p.bg_void).fg(p.slate);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].set_symbol(" ").set_style(void_style);
        }
    }
    if area.height < 9 || area.width < 36 {
        buf.set_stringn(
            area.x + 1,
            area.y + 1,
            "Foundry Floor (expand terminal to view 6 rooms)",
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.amber),
        );
        return;
    }

    let legend = if state.repo_scope == "ALL" {
        "SCOPE: ALL REPOS · Click Room or Agent · 6-Room Foundry Floor".to_string()
    } else {
        format!(
            "SCOPE: [{}] (other repos dimmed) · 6-Room Foundry Floor",
            clean(state.repo_scope)
        )
    };
    buf.set_stringn(
        area.x + 1,
        area.y,
        &legend,
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_panel)
            .fg(if state.repo_scope == "ALL" {
                p.slate
            } else {
                p.cyan
            }),
    );

    let map_top = area.y + 1;
    let map_h = area.height.saturating_sub(1);
    let corridor_h = 3u16.min(map_h.saturating_sub(6)).max(1);
    let upper_h = (map_h.saturating_sub(corridor_h)) / 2;
    let lower_h = map_h.saturating_sub(corridor_h + upper_h);
    let corridor_y = map_top + upper_h;

    let col_w = area.width / 3;
    let last_w = area.width - col_w * 2;
    let room_rects = [
        Rect::new(area.x, map_top, col_w, upper_h),
        Rect::new(area.x + col_w, map_top, col_w, upper_h),
        Rect::new(area.x + col_w * 2, map_top, last_w, upper_h),
        Rect::new(area.x, corridor_y + corridor_h, col_w, lower_h),
        Rect::new(area.x + col_w, corridor_y + corridor_h, col_w, lower_h),
        Rect::new(area.x + col_w * 2, corridor_y + corridor_h, last_w, lower_h),
    ];

    let mid_y = corridor_y + corridor_h / 2;
    let rail_style = Style::default().bg(p.bg_void).fg(p.border_bright);
    for x in area.x..area.right() {
        buf[(x, mid_y)].set_symbol("═").set_style(rail_style);
    }
    let label = " ══ X-REPO SYNC CORRIDOR ══ ";
    let lx = area.x + area.width.saturating_sub(label.chars().count() as u16) / 2;
    buf.set_stringn(
        lx,
        mid_y,
        label,
        usize::from(area.right().saturating_sub(lx)),
        Style::default().bg(p.bg_void).fg(p.cyan),
    );

    if state.show_packets && area.width > 4 {
        let packet_specs = [
            ('»', p.amber, 1usize, 0u64),
            ('♦', p.cyan, 1usize, 17u64),
            ('▪', p.emerald, 0usize, 9u64),
            ('»', p.magenta, 0usize, 29u64),
        ];
        let span = u64::from(area.width.saturating_sub(2)).max(1);
        for (ch, color, dir, offset) in packet_specs {
            let pos = ((state.tick.wrapping_add(offset)) % span) as u16;
            let px = if dir == 1 {
                area.x + 1 + pos
            } else {
                area.right().saturating_sub(2 + pos)
            };
            if px < area.right() {
                buf[(px, mid_y)].set_symbol(&ch.to_string()).set_style(
                    Style::default()
                        .bg(p.bg_void)
                        .fg(color)
                        .add_modifier(Modifier::BOLD),
                );
            }
        }
    }

    if state.show_trails {
        let trail_style = Style::default().bg(p.bg_void).fg(p.border_mid);
        for rect in &room_rects {
            let door_x = rect.x + rect.width / 2;
            if rect.bottom() <= corridor_y {
                for ty in rect.bottom()..mid_y {
                    buf[(door_x, ty)].set_symbol("│").set_style(trail_style);
                }
            } else {
                for ty in (mid_y + 1)..rect.y {
                    buf[(door_x, ty)].set_symbol("│").set_style(trail_style);
                }
            }
        }
    }

    let mut occupants: BTreeMap<usize, Vec<&AgentSlot>> = BTreeMap::new();
    for slot in state.snapshot.slots.values() {
        let r = room_for_slot(slot);
        occupants.entry(r as usize).or_default().push(slot);
    }
    for group in occupants.values_mut() {
        group.sort_by_key(|s| s.slot_index);
    }

    for (idx, (room, rect)) in FoundryRoom::ALL.into_iter().zip(room_rects).enumerate() {
        if rect.width < 6 || rect.height < 3 {
            continue;
        }
        let is_selected = state.selected_room == Some(room);
        let accent = room.accent(p);
        let border_color = if is_selected {
            p.amber
        } else if state.focused {
            accent
        } else {
            p.border_bright
        };
        let border_style = Style::default().bg(p.bg_panel).fg(border_color);
        let right = rect.right() - 1;
        let bottom = rect.bottom() - 1;

        for y in (rect.y + 1)..bottom {
            for x in (rect.x + 1)..right {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(Style::default().bg(p.bg_panel));
            }
        }
        for x in (rect.x + 1)..right {
            buf[(x, rect.y)].set_symbol("─").set_style(border_style);
            buf[(x, bottom)].set_symbol("─").set_style(border_style);
        }
        for y in (rect.y + 1)..bottom {
            buf[(rect.x, y)].set_symbol("│").set_style(border_style);
            buf[(right, y)].set_symbol("│").set_style(border_style);
        }
        buf[(rect.x, rect.y)]
            .set_symbol("┌")
            .set_style(border_style);
        buf[(right, rect.y)].set_symbol("┐").set_style(border_style);
        buf[(rect.x, bottom)]
            .set_symbol("└")
            .set_style(border_style);
        buf[(right, bottom)].set_symbol("┘").set_style(border_style);

        let door_x = rect.x + rect.width / 2;
        let door_y = if idx < 3 { bottom } else { rect.y };
        buf[(door_x, door_y)]
            .set_symbol("╬")
            .set_style(Style::default().bg(p.bg_panel).fg(accent));

        let title = format!(" {} ", room.id());
        buf.set_stringn(
            rect.x + 2,
            rect.y,
            &title,
            usize::from(rect.width.saturating_sub(4)),
            Style::default()
                .bg(p.bg_panel)
                .fg(accent)
                .add_modifier(Modifier::BOLD),
        );

        let sub_y = rect.y + 1;
        if sub_y < bottom {
            buf.set_stringn(
                rect.x + 2,
                sub_y,
                room.subtitle(),
                usize::from(rect.width.saturating_sub(4)),
                Style::default().bg(p.bg_panel).fg(p.slate),
            );
        }

        hits.push(rect, Hit::Row(HIT_ROOM_BASE + idx));

        if let Some(agents) = occupants.get(&idx) {
            for (agent_row, slot) in agents.iter().enumerate() {
                let ay = rect.y + 2 + agent_row as u16;
                if ay >= bottom {
                    break;
                }
                let in_scope = state.repo_scope == "ALL"
                    || slot
                        .repo_id
                        .as_deref()
                        .is_none_or(|r| r == state.repo_scope);
                let glyph = match slot.status {
                    SlotStatus::Working => "☺",
                    SlotStatus::BlockedUser => "?",
                    SlotStatus::Error => "!",
                    SlotStatus::WakingUp => "^",
                    _ => "·",
                };
                let repo_color = slot
                    .repo_id
                    .as_deref()
                    .and_then(|id| state.snapshot.repos.get(id))
                    .map(|r| parse_hex_color(&r.color, accent))
                    .unwrap_or(accent);
                let fg = if !in_scope {
                    p.border_bright
                } else if state.selected_agent == Some(slot.slot_index) {
                    p.amber
                } else {
                    repo_color
                };
                let mut line = format!("{glyph} {}", clean(&slot.dwarf_name));
                if state.show_bubbles
                    && in_scope
                    && let Some(bubble) = slot.bubble.as_deref().filter(|b| !b.is_empty())
                {
                    line.push_str(&format!(" «{}»", clean(bubble)));
                }
                let row_style = if state.selected_agent == Some(slot.slot_index) {
                    Style::default()
                        .bg(p.bg_elevated)
                        .fg(fg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().bg(p.bg_panel).fg(fg)
                };
                buf.set_stringn(
                    rect.x + 2,
                    ay,
                    &line,
                    usize::from(rect.width.saturating_sub(4)),
                    row_style,
                );
                hits.push(
                    Rect::new(rect.x + 2, ay, rect.width.saturating_sub(4), 1),
                    Hit::Row(HIT_FLOOR_AGENT_BASE + slot.slot_index as usize),
                );
            }
        }
    }
}
