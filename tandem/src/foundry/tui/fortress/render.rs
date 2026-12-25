//! Draws the fortress: a cached stone background, then torches, dwarves and speech.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::map::{Map, RoomId};
use super::sim::{Dwarf, SEAT_WIDTH, Sim, carried};
use crate::foundry::orchestrator::supervisor::slot_role;
use crate::foundry::store::models::{
    AgentSlot, FactoryStatus, SlotRole, SlotStatus, TaskStatus, VcsProvider,
};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::chat_pane::wrap;
use crate::foundry::tui::personas::{DwarfPersona, badge_lines};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

/// External text as one line whose width every terminal agrees on: no escapes,
/// joiners or emoji variation selectors.
pub fn plain_line(text: &str) -> String {
    clean(text)
        .chars()
        .filter(|c| !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{fe00}'..='\u{fe0f}'))
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

/// Writes inside `clip` only, so nothing can push past a wall.
fn put(buf: &mut Buffer, clip: Rect, x: u16, y: u16, text: &str, style: Style) {
    if y < clip.y || y >= clip.bottom() || x < clip.x || x >= clip.right() {
        return;
    }
    buf.set_stringn(x, y, text, usize::from(clip.right() - x), style);
}

fn offset(rect: Rect, area: Rect) -> Rect {
    Rect::new(area.x + rect.x, area.y + rect.y, rect.width, rect.height)
}

/// The walls, corridors and room names, which change only with the size.
pub fn background(map: &Map) -> Buffer {
    let area = Rect::new(0, 0, map.width, map.height);
    let mut buf = Buffer::empty(area);
    let stone = Style::default().fg(Color::DarkGray);
    for y in 0..map.height {
        for x in 0..map.width {
            let edge = x == 0 || y == 0 || x == map.width - 1 || y == map.height - 1;
            if edge {
                buf[(x, y)].set_symbol("▓").set_style(stone);
            } else if map.walkable((x, y)) && map.room_at((x, y)).is_none() {
                buf[(x, y)].set_symbol("·").set_style(stone);
            }
        }
    }
    for room in RoomId::ALL {
        let rect = map.room(room);
        let (right, bottom) = (rect.right() - 1, rect.bottom() - 1);
        for x in rect.x + 1..right {
            buf[(x, rect.y)].set_symbol("═");
            buf[(x, bottom)].set_symbol("═");
        }
        for y in rect.y + 1..bottom {
            buf[(rect.x, y)].set_symbol("║");
            buf[(right, y)].set_symbol("║");
        }
        buf[(rect.x, rect.y)].set_symbol("╔");
        buf[(right, rect.y)].set_symbol("╗");
        buf[(rect.x, bottom)].set_symbol("╚");
        buf[(right, bottom)].set_symbol("╝");
        let title = Rect::new(rect.x + 2, rect.y, rect.width.saturating_sub(4), 1);
        let name = if room.title().width() + 2 <= usize::from(title.width) {
            room.title()
        } else {
            room.short_title()
        };
        put(
            &mut buf,
            title,
            title.x,
            title.y,
            &format!(" {name} "),
            Style::default().add_modifier(Modifier::BOLD),
        );
        let (x, y) = map.door(room);
        // The door goes on last, and never over the room's name.
        if y != rect.y || buf[(x, y)].symbol() == "═" {
            buf[(x, y)].set_symbol("╬");
        }
    }
    buf
}

/// `@A<slot>` for a worker, `@P1` and `@R1` for planners and reviewers; the
/// orchestrator has none.
pub fn slot_label(slot: &AgentSlot, snapshot: &Snapshot) -> Option<String> {
    let role = slot_role(slot)?;
    let letter = match role {
        SlotRole::Planner => 'P',
        SlotRole::Reviewer => 'R',
        _ => return Some(format!("@A{}", slot.slot_index)),
    };
    let number = 1 + snapshot
        .slots
        .values()
        .filter(|s| slot_role(s) == Some(role) && s.slot_index < slot.slot_index)
        .count();
    Some(format!("@{letter}{number}"))
}

/// The glyph for what a slot is doing, or its plain character.
fn glyph(slot: &AgentSlot, snapshot: &Snapshot, ascii: bool) -> &'static str {
    let task = slot
        .current_task
        .as_ref()
        .and_then(|task| snapshot.tasks.get(task))
        .map(|task| task.status);
    let (fancy, plain) = match (slot.status, task) {
        (SlotStatus::Working, Some(TaskStatus::InReview)) => ("🔍", "R"),
        (SlotStatus::Working, Some(TaskStatus::WaitingCi)) => ("⏳", "C"),
        (SlotStatus::Working, _) => ("⚒", "*"),
        (SlotStatus::BlockedUser, _) => ("💬❓", "?"),
        (SlotStatus::Error, _) => ("⚠", "x"),
        (SlotStatus::WakingUp, _) => ("☀", "^"),
        (SlotStatus::PausedHotfix | SlotStatus::IdlePub | SlotStatus::TerminatedQuarters, _) => {
            ("💤", "z")
        }
    };
    if ascii { plain } else { fancy }
}

fn badge(slot: &AgentSlot, snapshot: &Snapshot, sim: &Sim) -> String {
    let glyph = glyph(slot, snapshot, sim.ascii);
    let word = match slot.status {
        SlotStatus::BlockedUser => "[BLOCKED]",
        SlotStatus::PausedHotfix => "[PAUSED]",
        SlotStatus::Error => "[ERROR]",
        // Waking ends at the forge; a worker starting is what changes the status.
        SlotStatus::WakingUp => {
            let arrived = sim
                .dwarves
                .get(&slot.slot_index)
                .is_some_and(Dwarf::arrived);
            if arrived { "[READY]" } else { "[WAKING]" }
        }
        SlotStatus::IdlePub | SlotStatus::TerminatedQuarters => "",
        SlotStatus::Working => match carried(slot, snapshot) {
            Some(VcsProvider::Github) => "[PR]",
            Some(VcsProvider::Gitlab) => "[MR]",
            None => "",
        },
    };
    let mut tag = glyph.to_string();
    if !word.is_empty() {
        tag.push(' ');
        tag.push_str(word);
    }
    if slot.status == SlotStatus::Working && snapshot.state.status == FactoryStatus::HotfixPreempt {
        tag.push_str(if sim.ascii { " !" } else { " 🔥" });
    }
    tag
}

fn progress(slot: &AgentSlot, snapshot: &Snapshot) -> Option<String> {
    let task = snapshot.tasks.get(slot.current_task.as_ref()?)?;
    let total = task.objectives_total.max(1);
    let filled = (task.objectives_done.min(total) * 4 / total) as usize;
    Some(format!(
        "[{}{}] {}/{}",
        "▓".repeat(filled),
        "░".repeat(4 - filled),
        task.objectives_done,
        task.objectives_total
    ))
}

/// A dwarf's two label lines: name and dwarven role, then the technical role.
pub fn labels(slot: &AgentSlot, snapshot: &Snapshot, sim: &Sim, width: usize) -> [String; 2] {
    let persona = DwarfPersona {
        dwarf_name: plain_line(&slot.dwarf_name),
        dwarf_role: plain_line(&slot.dwarf_role),
        tech_role: plain_line(&slot.tech_role),
    };
    let tag = badge(slot, snapshot, sim);
    let sprite = if sim.ascii {
        "@".to_string()
    } else {
        sim.sprite(slot.slot_index)
            .map_or_else(|| "🧔".to_string(), |s| plain_line(&s))
    };
    // The status and label go before the name, so a narrow seat never cuts
    // them off.
    let mark = match slot_label(slot, snapshot) {
        Some(label) => format!("{sprite} {tag} {label} "),
        None => format!("{sprite} {tag} "),
    };
    let [first, second] = badge_lines(&persona, width.saturating_sub(mark.width()));
    let second = match progress(slot, snapshot) {
        Some(bar) => format!("   {second}  {bar}"),
        None => format!("   {second}"),
    };
    [format!("{mark}{first}"), second]
}

pub struct Scene<'a> {
    pub map: &'a Map,
    pub sim: &'a Sim,
    pub snapshot: &'a Snapshot,
    pub selected: Option<u32>,
    /// Which of the two torch colours and blocked marks to show.
    pub flicker: bool,
}

impl Scene<'_> {
    pub fn draw(&self, area: Rect, buf: &mut Buffer, hits: &mut HitMap) {
        let flame = if self.flicker {
            Color::Red
        } else {
            Color::Yellow
        };
        let torch = if self.sim.ascii { "*" } else { "🔥" };
        for (x, y) in self.map.torches {
            put(
                buf,
                area,
                area.x + x,
                area.y + y,
                torch,
                Style::default().fg(flame),
            );
        }
        let mut speeches: Vec<(RoomId, String)> = Vec::new();
        let mut hidden: std::collections::BTreeMap<RoomId, usize> = Default::default();
        let mut occupied: std::collections::BTreeMap<RoomId, u16> = Default::default();

        let mut slots: Vec<&AgentSlot> = self.snapshot.slots.values().collect();
        slots.sort_by_key(|slot| slot.slot_index);
        for slot in slots {
            let Some(dwarf) = self.sim.dwarves.get(&slot.slot_index) else {
                continue;
            };
            if dwarf.walking() {
                let (x, y) = dwarf.position;
                // The wide sprite needs the next column too; beside a wall it
                // would paint over it.
                let sprite = if self.sim.ascii {
                    "@"
                } else if self.map.walkable((x + 1, y)) {
                    "🧔"
                } else {
                    "☺"
                };
                put(buf, area, area.x + x, area.y + y, sprite, Style::default());
                continue;
            }
            let rect = offset(self.map.room(dwarf.room), area);
            let inner = Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2);
            let Some((x, y)) = dwarf.seat else {
                *hidden.entry(dwarf.room).or_default() += 1;
                continue;
            };
            let (x, y) = (area.x + x, area.y + y);
            let columns = (inner.width / SEAT_WIDTH).max(1);
            let seat = Rect::new(x, y, (inner.width / columns).min(inner.right() - x), 2);
            let clip = seat.intersection(inner);
            let mut style = Style::default();
            if self.selected == Some(slot.slot_index) {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let [first, second] = labels(slot, self.snapshot, self.sim, usize::from(seat.width));
            // A blocked dwarf's line pulses with the torches.
            let alert = if slot.status != SlotStatus::BlockedUser {
                style
            } else if self.flicker {
                style.fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                style.fg(Color::Yellow)
            };
            put(buf, clip, x, y, &first, alert);
            put(
                buf,
                clip,
                x,
                y + 1,
                &second,
                Style::default().fg(Color::Gray),
            );
            hits.push(clip, Hit::Row(slot.slot_index as usize));
            let used = occupied.entry(dwarf.room).or_default();
            *used = (*used).max(y + 2 - inner.y);
            if let Some(speech) = self.sim.speech(slot, self.snapshot) {
                let name = plain_line(&slot.dwarf_name);
                let name = name.split_whitespace().next().unwrap_or_default();
                speeches.push((dwarf.room, format!("{name}: \"{}\"", plain_line(&speech))));
            }
        }

        // What is being said goes below the seats, where no one sits.
        for room in RoomId::ALL {
            let rect = offset(self.map.room(room), area);
            let inner = Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2);
            let mut y = inner.y + occupied.get(&room).copied().unwrap_or(0);
            for (_, speech) in speeches.iter().filter(|(at, _)| *at == room) {
                for row in wrap(speech, usize::from(inner.width)) {
                    put(
                        buf,
                        inner,
                        inner.x,
                        y,
                        &row,
                        Style::default().fg(Color::Cyan),
                    );
                    y += 1;
                }
            }
            if let Some(count) = hidden.get(&room) {
                let clip = Rect::new(rect.x + 1, rect.bottom() - 1, rect.width - 2, 1);
                put(
                    buf,
                    clip,
                    clip.x,
                    clip.y,
                    &format!(" +{count} more "),
                    Style::default(),
                );
            }
        }
    }
}

/// The same rooms as a list, for a canvas too small to draw them. Returns each
/// row with the slot it belongs to.
pub fn cards(snapshot: &Snapshot, sim: &Sim, width: usize) -> Vec<(Option<u32>, String)> {
    let mut rows = Vec::new();
    let mut slots: Vec<&AgentSlot> = snapshot.slots.values().collect();
    slots.sort_by_key(|slot| slot.slot_index);
    for room in RoomId::ALL {
        rows.push((None, format!("── {} ──", room.title())));
        for slot in &slots {
            let index = slot.slot_index;
            if sim.dwarves.get(&index).is_none_or(|d| d.room != room) {
                continue;
            }
            for line in labels(slot, snapshot, sim, width) {
                rows.push((Some(index), line));
            }
            if let Some(speech) = sim.speech(slot, snapshot) {
                for line in wrap(&format!("   \"{}\"", plain_line(&speech)), width) {
                    rows.push((Some(index), line));
                }
            }
        }
    }
    rows
}
