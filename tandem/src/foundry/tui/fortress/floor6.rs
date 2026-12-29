//! 6-room Foundry floor map: FORGE, WORKSHOP, ARCHIVES, TAVERN, DEPOT, BASTION
//! connected by the central X-Repo Sync Corridor. It is drawn as a cave fortress, or
//! as plain boxes in panes too small for caverns.

use std::collections::BTreeMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::cave_floor;
use super::pathfind::NormPoint;
pub use super::walkers::Floor6Animator;
use super::walkers::{AgentMotion, is_despawned, is_dismissed, waits_outside};
use crate::foundry::store::models::{AgentSlot, SlotStatus};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::theme::{Palette, parse_hex_color};
use crate::mcp::foundry_agents::default_room_for_role;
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
    pub animator: Option<&'a Floor6Animator>,
    pub palette: &'a Palette,
    pub focused: bool,
    pub ascii: bool,
    /// The time agents' idle minutes are counted to, in seconds.
    pub now: f64,
}

pub(super) fn in_scope(state: &Floor6State<'_>, slot: &AgentSlot) -> bool {
    state.repo_scope == "ALL"
        || slot
            .repo_id
            .as_deref()
            .is_none_or(|repo| repo == state.repo_scope)
}

pub(super) fn agent_color(state: &Floor6State<'_>, slot: &AgentSlot, accent: Color) -> Color {
    let p = state.palette;
    if !in_scope(state, slot) {
        return p.border_bright;
    }
    if state.selected_agent == Some(slot.slot_index) {
        return p.amber;
    }
    slot.repo_id
        .as_deref()
        .and_then(|id| state.snapshot.repos.get(id))
        .map_or(accent, |repo| parse_hex_color(&repo.color, accent))
}

pub(super) fn agent_glyph(slot: &AgentSlot, ascii: bool) -> &'static str {
    match slot.status {
        SlotStatus::Working | SlotStatus::IdlePub if ascii => "@",
        SlotStatus::Working | SlotStatus::IdlePub => "☺",
        SlotStatus::BlockedUser => "?",
        SlotStatus::Error => "!",
        SlotStatus::WakingUp => "^",
        _ if ascii => "-",
        _ => "·",
    }
}

/// The agent's first name, at most `max` characters of it.
pub(super) fn short_name(slot: &AgentSlot, max: usize) -> String {
    clean(&slot.dwarf_name)
        .split_whitespace()
        .next()
        .unwrap_or("dwarf")
        .chars()
        .take(max)
        .collect()
}

/// Where the floor shows an agent, for lists beside it.
pub fn whereabouts(slot: &AgentSlot) -> &'static str {
    if is_despawned(slot) {
        "despawned"
    } else if is_dismissed(slot) {
        "dismissed"
    } else if waits_outside(slot) {
        "surface"
    } else {
        room_for_slot(slot).id()
    }
}

pub(super) fn room_for_slot(slot: &AgentSlot) -> FoundryRoom {
    if let Some(room) = FoundryRoom::from_id(&slot.room) {
        return room;
    }
    match slot.tech_role.as_str() {
        "planner" => FoundryRoom::Archives,
        "reviewer" | "security" | "hotfixer" => FoundryRoom::Bastion,
        "integrator" => FoundryRoom::Depot,
        "frontend" | "designer" => FoundryRoom::Workshop,
        "orchestrator" => FoundryRoom::Tavern,
        role => FoundryRoom::from_id(default_room_for_role(role)).unwrap_or(FoundryRoom::Forge),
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
    if let Some((animator, cave)) = state.animator.and_then(|a| Some((a, a.cave()?)))
        && cave.width <= area.width
        && cave.height <= map_h
    {
        let map = Rect::new(area.x, map_top, area.width, map_h);
        cave_floor::render(map, buf, state, animator, cave, hits);
        return;
    }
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
    let mut transit: Vec<(&AgentSlot, &AgentMotion)> = Vec::new();
    for slot in state.snapshot.slots.values().filter(|s| !is_despawned(s)) {
        if let Some(motion) = state
            .animator
            .and_then(|anim| anim.motion(slot.slot_index))
            .filter(|m| m.in_transit())
        {
            transit.push((slot, motion));
        } else {
            let r = room_for_slot(slot);
            occupants.entry(r as usize).or_default().push(slot);
        }
    }
    transit.sort_by_key(|(s, _)| s.slot_index);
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
                let in_scope = in_scope(state, slot);
                let glyph = agent_glyph(slot, state.ascii);
                let fg = agent_color(state, slot, accent);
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

    let ascii = state.ascii;
    let to_cell = |pt: NormPoint| -> (u16, u16) {
        let x = area
            .x
            .saturating_add(
                (pt.x.clamp(0.0, 1.0) * f32::from(area.width.saturating_sub(1))).round() as u16,
            )
            .min(area.right().saturating_sub(1));
        let y = map_top
            .saturating_add(
                (pt.y.clamp(0.0, 1.0) * f32::from(map_h.saturating_sub(1))).round() as u16,
            )
            .min(area.bottom().saturating_sub(1));
        (x, y)
    };
    for (slot, motion) in transit {
        let room = room_for_slot(slot);
        let accent = room.accent(p);
        let in_scope = in_scope(state, slot);
        let fg = if !in_scope {
            p.border_bright
        } else if state.selected_agent == Some(slot.slot_index) {
            p.amber
        } else {
            accent
        };
        if state.show_trails && in_scope {
            let dot = if ascii { "." } else { "·" };
            for &tp in &motion.trail {
                let (tx, ty) = to_cell(tp);
                buf[(tx, ty)]
                    .set_symbol(dot)
                    .set_style(Style::default().bg(p.bg_void).fg(accent));
            }
        }
        let (ax, ay) = to_cell(motion.position);
        let short_name = short_name(slot, 12);
        let arrow = if ascii { "->" } else { "→" };
        let label = if state.show_bubbles && in_scope {
            format!("@ {short_name} {arrow} {}", room.id())
        } else {
            format!("@ {short_name}")
        };
        let max_w = usize::from(area.right().saturating_sub(ax));
        if max_w > 0 {
            let shown_w = label.chars().count().min(max_w) as u16;
            buf.set_stringn(
                ax,
                ay,
                &label,
                max_w,
                Style::default()
                    .bg(p.bg_elevated)
                    .fg(fg)
                    .add_modifier(Modifier::BOLD),
            );
            hits.push(
                Rect::new(ax, ay, shown_w.max(1), 1),
                Hit::Row(HIT_FLOOR_AGENT_BASE + slot.slot_index as usize),
            );
        }
    }
}

#[cfg(test)]
mod animation_tests {
    use super::super::walkers::MAX_TRAIL_CELLS;
    use super::*;
    use crate::foundry::store::models::{AgentSlot, SlotRole};
    use crate::foundry::tui::theme::ThemeName;

    fn slot_in(idx: u32, room: &str) -> AgentSlot {
        AgentSlot {
            id: format!("slot-{idx}"),
            slot_index: idx,
            dwarf_name: "Urist Ironbeard".into(),
            dwarf_role: "Forge Master".into(),
            tech_role: "backend".into(),
            role: Some(SlotRole::Coder),
            status: SlotStatus::Working,
            current_task: None,
            pid: None,
            heartbeat_at: None,
            room: room.into(),
            pos_x: 0,
            pos_y: 0,
            activity: String::new(),
            mood: "focused".into(),
            last_task: None,
            prs_merged: 0,
            repo_id: None,
            cli: None,
            model: None,
            tools: vec![],
            bubble: None,
            convo_log: vec![],
            idle_since: None,
            despawned_at: None,
        }
    }

    #[test]
    fn animator_walks_across_corridor_and_arrives() {
        let mut snap = Snapshot::default();
        snap.slots.insert("slot-1".into(), slot_in(1, "ARCHIVES"));
        let mut anim = Floor6Animator::new(false);
        anim.sync_snapshot(&snap);
        assert!(!anim.motion(1).unwrap().in_transit());

        snap.slots.insert("slot-1".into(), slot_in(1, "FORGE"));
        anim.sync_snapshot(&snap);
        assert!(anim.motion(1).unwrap().in_transit());

        anim.step();
        let mid = anim.motion(1).unwrap();
        assert!(mid.in_transit());
        assert!(!mid.trail.is_empty());

        for _ in 0..20 {
            anim.step();
        }
        assert!(!anim.motion(1).unwrap().in_transit());
        assert!(anim.motion(1).unwrap().trail.is_empty());
    }

    #[test]
    fn animator_respects_reduced_motion_and_bounds_stress() {
        let mut snap = Snapshot::default();
        snap.slots.insert("slot-1".into(), slot_in(1, "ARCHIVES"));
        let mut rm = Floor6Animator::new(true);
        rm.sync_snapshot(&snap);
        snap.slots.insert("slot-1".into(), slot_in(1, "BASTION"));
        rm.sync_snapshot(&snap);
        assert!(!rm.motion(1).unwrap().in_transit());

        let mut anim = Floor6Animator::new(false);
        for step in 0..1000 {
            let room = FoundryRoom::ALL[step % 6].id();
            for s in 0..32u32 {
                snap.slots.insert(format!("slot-{s}"), slot_in(s, room));
            }
            anim.sync_snapshot(&snap);
            anim.step();
            if let Some(m) = anim.motion(0) {
                assert!(m.trail.len() <= MAX_TRAIL_CELLS);
            }
        }
        let palette = ThemeName::Foundry.palette();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut hits = HitMap::default();
        render_floor6(
            area,
            &mut buf,
            &Floor6State {
                snapshot: &snap,
                repo_scope: "ALL",
                selected_room: None,
                selected_agent: None,
                show_bubbles: true,
                show_trails: true,
                show_packets: true,
                tick: 1,
                animator: Some(&anim),
                palette: &palette,
                focused: false,
                ascii: false,
                now: 0.0,
            },
            &mut hits,
        );
    }
}
