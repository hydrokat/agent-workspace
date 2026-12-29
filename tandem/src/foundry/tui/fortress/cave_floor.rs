//! The cave fortress with everyone in it: room panels, agents inside, walking and
//! waiting outside.

use std::borrow::Cow;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::cave::{CaveMap, WAIT_WIDTH};
use super::cave_render::{Terrain, signs};
use super::floor6::{
    Floor6State, FoundryRoom, HIT_FLOOR_AGENT_BASE, HIT_ROOM_BASE, agent_color, agent_glyph,
    in_scope, room_for_slot, short_name,
};
use super::walkers::{AgentMotion, Floor6Animator, Place, denorm, is_despawned, is_dismissed};
use crate::foundry::store::models::AgentSlot;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

const WALKER_NAME: usize = 12;

/// One pane's worth of drawing.
struct Scene<'a, 'b> {
    area: Rect,
    buf: &'b mut Buffer,
    hits: &'b mut HitMap,
    state: &'a Floor6State<'a>,
    cave: &'a CaveMap,
    slots: Vec<&'a AgentSlot>,
}

pub(super) fn render(
    area: Rect,
    buf: &mut Buffer,
    state: &Floor6State<'_>,
    animator: &Floor6Animator,
    cave: &CaveMap,
    hits: &mut HitMap,
) {
    let area = Rect::new(
        area.x + area.width.saturating_sub(cave.width) / 2,
        area.y + area.height.saturating_sub(cave.height) / 2,
        cave.width.min(area.width),
        cave.height.min(area.height),
    );
    let still = animator.reduced_motion;
    Terrain {
        map: cave,
        palette: state.palette,
        accents: FoundryRoom::ALL.map(|room| room.accent(state.palette)),
        ascii: state.ascii,
        tick: if still { 0 } else { state.tick },
        packets: state.show_packets && !still,
    }
    .render(area, buf);

    let mut slots: Vec<&AgentSlot> = state.snapshot.slots.values().collect();
    slots.sort_by_key(|slot| slot.slot_index);
    let mut scene = Scene {
        area,
        buf,
        hits,
        state,
        cave,
        slots,
    };
    for room in FoundryRoom::ALL {
        scene.room(room, animator);
    }
    scene.trails(animator);
    scene.surface(animator);
    scene.walkers(animator);
}

impl Scene<'_, '_> {
    fn style(&self) -> Style {
        Style::default()
            .bg(self.state.palette.bg_panel)
            .fg(self.state.palette.slate)
    }

    /// Writes on the map, cut at `width` columns.
    fn put(&mut self, x: u16, y: u16, text: &str, width: u16, style: Style) {
        let room = self.area.width.saturating_sub(x).min(width);
        let text = match self.state.ascii {
            true => text.replace('·', "-").replace(['«', '»'], "|").into(),
            false => Cow::Borrowed(text),
        };
        if y < self.area.height && room > 0 {
            self.buf.set_stringn(
                self.area.x + x,
                self.area.y + y,
                text,
                usize::from(room),
                style,
            );
        }
    }

    fn click(&mut self, rect: Rect, id: usize) {
        let on_map = Rect::new(
            self.area.x + rect.x,
            self.area.y + rect.y,
            rect.width,
            rect.height,
        )
        .intersection(self.area);
        self.hits.push(on_map, Hit::Row(id));
    }

    fn agent_style(&self, slot: &AgentSlot, room: FoundryRoom) -> Style {
        let style = self.style().fg(agent_color(
            self.state,
            slot,
            room.accent(self.state.palette),
        ));
        if self.state.selected_agent == Some(slot.slot_index) {
            style
                .bg(self.state.palette.bg_elevated)
                .add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }

    fn room(&mut self, room: FoundryRoom, animator: &Floor6Animator) {
        let p = self.state.palette;
        let panel = self.cave.panels[room as usize];
        let at_home = |slot: &&AgentSlot| room_for_slot(slot) == room && !is_despawned(slot);
        let staff: Vec<&AgentSlot> = self.slots.iter().copied().filter(at_home).collect();
        let inside = |slot: &&AgentSlot| {
            !is_dismissed(slot)
                && animator
                    .motion(slot.slot_index)
                    .is_none_or(|motion| motion.to == Place::Room(room) && !motion.in_transit())
        };
        let present: Vec<&AgentSlot> = staff.iter().copied().filter(inside).collect();
        let dismissed: Vec<&AgentSlot> = staff
            .iter()
            .copied()
            .filter(|slot| is_dismissed(slot))
            .collect();
        let members = staff.len() - dismissed.len();

        self.click(
            self.cave.caverns[room as usize],
            HIT_ROOM_BASE + room as usize,
        );
        self.frame(room, panel, &format!("[{}/{members}]", present.len()));

        let inner = Rect::new(panel.x + 2, panel.y + 1, panel.width - 4, panel.height - 2);
        let mut row = inner.y;
        if inner.height >= 3 {
            self.put(inner.x, row, room.subtitle(), inner.width, self.style());
            row += 1;
        }
        if present.is_empty() {
            let dash = if self.state.ascii { "--" } else { "──" };
            let text = match inner.width {
                0..=14 => "0 agents".to_string(),
                15..=20 => "idle · 0 agents".to_string(),
                _ => format!("{dash} idle · 0 agents {dash}"),
            };
            self.put(
                inner.x,
                row,
                &text,
                inner.width,
                self.style().fg(p.border_bright),
            );
            row += 1;
        }
        let listed: Vec<&AgentSlot> = present.into_iter().chain(dismissed).collect();
        let space = usize::from(inner.bottom().saturating_sub(row));
        let shown = if listed.len() > space {
            space.saturating_sub(1)
        } else {
            listed.len()
        };
        let mut spare = space - listed.len().min(space);
        for slot in &listed[..shown] {
            let line = Rect::new(inner.x, row, inner.width, 1);
            row += 1;
            for said in self.list_agent(slot, room, line, spare) {
                self.put(inner.x + 2, row, &said, inner.width - 2, self.style());
                row += 1;
                spare -= 1;
            }
        }
        if shown < listed.len() && row < inner.bottom() {
            let more = format!("+{} more", listed.len() - shown);
            self.put(inner.x, row, &more, inner.width, self.style());
        }
    }

    /// Lists an agent and what it says. Words that do not fit beside its name are
    /// returned as further lines, when there are enough `spare` ones.
    fn list_agent(
        &mut self,
        slot: &AgentSlot,
        room: FoundryRoom,
        line: Rect,
        spare: usize,
    ) -> Vec<String> {
        let mut below = Vec::new();
        let p = self.state.palette;
        let glyph = agent_glyph(slot, self.state.ascii);
        let mut text = format!("{glyph} {}", clean(&slot.dwarf_name));
        if text.chars().count() > usize::from(line.width) {
            text = format!("{glyph} {}", short_name(slot, WALKER_NAME));
        }
        let mut style = self.agent_style(slot, room);
        if is_dismissed(slot) {
            text.push_str(" (dismissed)");
            if self.state.selected_agent != Some(slot.slot_index) {
                style = style.fg(p.border_bright);
            }
        } else if self.state.show_bubbles
            && in_scope(self.state, slot)
            && let Some(bubble) = slot.bubble.as_deref().filter(|text| !text.is_empty())
        {
            let bubble = clean(bubble);
            let beside = format!("{text} «{bubble}»");
            let wrapped = wrap(&bubble, usize::from(line.width) - 2);
            if beside.chars().count() <= usize::from(line.width) {
                text = beside;
            } else if wrapped.len() <= spare {
                below = wrapped;
            } else {
                text = shorten(&beside, usize::from(line.width));
            }
        }
        self.put(line.x, line.y, &text, line.width, style);
        self.click(line, HIT_FLOOR_AGENT_BASE + slot.slot_index as usize);
        below
    }

    fn frame(&mut self, room: FoundryRoom, panel: Rect, count: &str) {
        let p = self.state.palette;
        let accent = room.accent(p);
        let line = if self.state.selected_room == Some(room) {
            p.white
        } else if self.state.focused {
            accent
        } else {
            p.border_bright
        };
        let style = self.style().fg(line);
        let [across, down, corners @ ..] = if self.state.ascii {
            ['=', '|', '+', '+', '+', '+']
        } else {
            ['═', '║', '╔', '╗', '╚', '╝']
        };
        let (right, bottom) = (panel.right() - 1, panel.bottom() - 1);
        for y in panel.y..=bottom {
            for x in panel.x..=right {
                let glyph = match (x, y) {
                    _ if (x, y) == (panel.x, panel.y) => corners[0],
                    _ if (x, y) == (right, panel.y) => corners[1],
                    _ if (x, y) == (panel.x, bottom) => corners[2],
                    _ if (x, y) == (right, bottom) => corners[3],
                    _ if y == panel.y || y == bottom => across,
                    _ if x == panel.x || x == right => down,
                    _ => ' ',
                };
                self.put(x, y, glyph.encode_utf8(&mut [0; 4]), 1, style);
            }
        }
        let title = format!(" {} ", room.id());
        let named = title.chars().count() as u16;
        let bold = self.style().fg(accent).add_modifier(Modifier::BOLD);
        self.put(panel.x + 2, panel.y, &title, panel.width - 4, bold);
        let counted = count.chars().count() as u16;
        if named + counted + 5 <= panel.width {
            self.put(right - 1 - counted, panel.y, count, counted, bold);
        }
    }

    /// Idle agents outside, and those just despawned.
    fn surface(&mut self, animator: &Floor6Animator) {
        let p = self.state.palette;
        let mut unplaced = 0;
        for slot in self.slots.clone() {
            let Some(motion) = animator.motion(slot.slot_index) else {
                continue;
            };
            let Place::Surface(place) = motion.to else {
                continue;
            };
            let Some(&(x, y)) = place.and_then(|place| self.cave.waits.get(place)) else {
                unplaced += 1;
                continue;
            };
            if motion.in_transit() {
                continue;
            }
            let idle = idle_label(slot.idle_since, self.state.now);
            let room = usize::from(WAIT_WIDTH).saturating_sub(idle.chars().count() + 3);
            let glyph = agent_glyph(slot, self.state.ascii);
            let text = format!("{glyph} {}{idle}", short_name(slot, room));
            let width = text.chars().count() as u16;
            let mut style = self.agent_style(slot, room_for_slot(slot));
            if self.state.selected_agent != Some(slot.slot_index) {
                style = style.bg(p.bg_void);
            }
            self.put(x, y, &text, width, style);
            self.click(
                Rect::new(x, y, width, 1),
                HIT_FLOOR_AGENT_BASE + slot.slot_index as usize,
            );
        }
        if unplaced > 0 {
            let text = format!(" +{unplaced} more idle ");
            let width = text.chars().count() as u16;
            let x = self.cave.width.saturating_sub(width + 1);
            self.put(x, 0, &text, width, self.style().bg(p.bg_void));
        }
        for (_, farewell) in animator.farewells() {
            let (x, y) = denorm(self.cave, farewell.position);
            let text = if self.state.ascii {
                "o << despawned"
            } else {
                "○ « despawned"
            };
            let style = self.style().bg(p.bg_void);
            self.put(x, y, text, WAIT_WIDTH, style);
        }
    }

    /// Dots behind the walking agents, under every label.
    fn trails(&mut self, animator: &Floor6Animator) {
        if !self.state.show_trails {
            return;
        }
        let signs = signs(self.cave, self.area);
        let dot = if self.state.ascii { "." } else { "•" };
        for slot in self.slots.clone() {
            let Some(motion) = animator.motion(slot.slot_index) else {
                continue;
            };
            if !in_scope(self.state, slot) {
                continue;
            }
            let p = self.state.palette;
            let style = Style::default()
                .bg(p.bg_void)
                .fg(room_for_slot(slot).accent(p));
            for &step in &motion.trail {
                let at = denorm(self.cave, step);
                if !signs.iter().any(|sign| sign.contains(at.into())) {
                    self.put(at.0, at.1, dot, 1, style);
                }
            }
        }
    }

    fn walkers(&mut self, animator: &Floor6Animator) {
        for slot in self.slots.clone() {
            if let Some(motion) = animator
                .motion(slot.slot_index)
                .filter(|motion| motion.in_transit())
            {
                self.walker(slot, motion);
            }
        }
    }

    fn walker(&mut self, slot: &AgentSlot, motion: &AgentMotion) {
        let p = self.state.palette;
        let room = room_for_slot(slot);
        let visible = in_scope(self.state, slot);
        let (x, y) = denorm(self.cave, motion.position);
        let mut text = format!(
            "{} {}",
            agent_glyph(slot, self.state.ascii),
            short_name(slot, WALKER_NAME)
        );
        if self.state.show_bubbles && visible {
            text.push_str(match (motion.to, self.state.ascii) {
                (Place::Surface(_), false) => " «",
                (Place::Surface(_), true) => " <<",
                (Place::Room(_), false) => " »",
                (Place::Room(_), true) => " >>",
            });
        }
        let width = text.chars().count() as u16;
        let x = x.min(self.cave.width.saturating_sub(width));
        let style = self
            .agent_style(slot, room)
            .bg(p.bg_elevated)
            .add_modifier(Modifier::BOLD);
        self.put(x, y, &text, width, style);
        self.click(
            Rect::new(x, y, width, 1),
            HIT_FLOOR_AGENT_BASE + slot.slot_index as usize,
        );
    }
}

/// How long an agent has waited outside, in whole minutes.
fn idle_label(since: Option<f64>, now: f64) -> String {
    match since.map(|since| ((now - since).max(0.0) / 60.0) as u64) {
        None | Some(0) => " idle <1m".to_string(),
        Some(minutes) => format!(" idle {minutes}m"),
    }
}

fn shorten(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let kept: String = text.chars().take(width.saturating_sub(2)).collect();
    format!("{}..", kept.trim_end())
}

/// `text` on lines of at most `width` characters, broken between words.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let word = shorten(word, width);
        match lines.last_mut() {
            Some(line) if line.chars().count() + word.chars().count() < width => {
                line.push(' ');
                line.push_str(&word);
            }
            _ => lines.push(word),
        }
    }
    lines
}
