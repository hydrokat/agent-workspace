//! The Foundry floor, its pub and its Quarters.

pub mod cave;
pub mod cave_floor;
pub mod cave_render;
pub mod floor6;
pub mod map;
pub mod pathfind;
pub mod render;
pub mod sim;
pub mod walkers;

pub use floor6::{Floor6Animator, Floor6State, FoundryRoom, render_floor6};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use self::map::{Map, Point, RoomId};
use self::render::{Scene, background, cards};
use self::sim::Sim;
use super::activities::Library;
use super::app::Snapshot;
use crate::ui::hits::{Hit, HitMap};

/// Ticks between torch flickers.
const FLICKER: u64 = 6;
/// The width the card list is laid out for before it has been drawn.
const CARD_WIDTH: u16 = 60;

/// What a frame shows that a tick can change.
type Look = Vec<(u32, Point, bool, Option<String>, Option<String>)>;

struct Floor {
    map: Map,
    background: Buffer,
}

pub struct Fortress {
    sim: Sim,
    floor: Option<Floor>,
    size: (u16, u16),
    selected: Option<u32>,
    reduced_motion: bool,
    ticks: u64,
    look: Look,
}

impl Fortress {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            sim: Sim::new(reduced_motion),
            floor: None,
            size: (0, 0),
            selected: None,
            reduced_motion,
            ticks: 0,
            look: Vec::new(),
        }
    }

    pub fn set_library(&mut self, library: Library) {
        self.sim.set_library(library);
    }

    pub fn set_ascii(&mut self, ascii: bool) {
        self.sim.ascii = ascii;
    }

    pub fn selected(&self) -> Option<u32> {
        self.selected
    }

    pub fn position_of(&self, slot: u32) -> Option<Point> {
        self.sim.dwarves.get(&slot).map(|d| d.position)
    }

    /// The room the dwarf is standing in; `None` in a corridor.
    pub fn room_of(&self, slot: u32) -> Option<RoomId> {
        let position = self.position_of(slot)?;
        self.floor.as_ref()?.map.room_at(position)
    }

    pub fn select(&mut self, slot: u32) {
        self.selected = Some(slot);
    }

    /// Moves the selection by one dwarf, wrapping at both ends.
    pub fn step_selection(&mut self, forward: bool) {
        let slots: Vec<u32> = self.sim.dwarves.keys().copied().collect();
        let Some(count) = std::num::NonZeroUsize::new(slots.len()) else {
            return;
        };
        let at = self
            .selected
            .and_then(|s| slots.iter().position(|&i| i == s));
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => count.get() - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count.get() - 1) % count,
        };
        self.selected = Some(slots[next]);
    }

    fn flicker(&self) -> bool {
        !self.reduced_motion && (self.ticks / FLICKER) % 2 == 1
    }

    fn look(&self, snapshot: &Snapshot) -> Look {
        snapshot
            .slots
            .values()
            .filter_map(|slot| {
                let index = slot.slot_index;
                let dwarf = self.sim.dwarves.get(&index)?;
                Some((
                    index,
                    dwarf.position,
                    dwarf.walking(),
                    self.sim.sprite(index),
                    self.sim.speech(slot, snapshot),
                ))
            })
            .collect()
    }

    fn sync(&mut self, snapshot: &Snapshot, placed: bool) {
        match &self.floor {
            Some(floor) => self.sim.sync(snapshot, &floor.map, placed),
            None => {
                // The card list still needs to know who is in which room.
                if let Some(map) = Map::build(map::MIN_WIDTH, map::MIN_HEIGHT) {
                    self.sim.sync(snapshot, &map, true);
                }
            }
        }
    }

    /// Advances one animation step; true when the next frame would differ.
    pub fn tick(&mut self, snapshot: &Snapshot) -> bool {
        if snapshot.slots.is_empty() {
            return false;
        }
        let flicker = self.flicker();
        self.ticks += 1;
        self.sync(snapshot, false);
        self.sim.tick();
        self.sync(snapshot, false);
        let look = self.look(snapshot);
        let changed = look != self.look || flicker != self.flicker();
        self.look = look;
        changed
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, hits: &mut HitMap, snapshot: &Snapshot) {
        let resized = self.size != (area.width, area.height);
        if resized {
            self.size = (area.width, area.height);
            self.floor = Map::build(area.width, area.height).map(|map| Floor {
                background: background(&map),
                map,
            });
        }
        self.sync(snapshot, resized);
        let Some(floor) = &self.floor else {
            return self.render_cards(area, buf, hits, snapshot);
        };
        for y in 0..floor.map.height {
            for x in 0..floor.map.width {
                buf[(area.x + x, area.y + y)] = floor.background[(x, y)].clone();
            }
        }
        Scene {
            map: &floor.map,
            sim: &self.sim,
            snapshot,
            selected: self.selected,
            flicker: self.flicker(),
        }
        .draw(area, buf, hits);
    }

    fn render_cards(&self, area: Rect, buf: &mut Buffer, hits: &mut HitMap, snapshot: &Snapshot) {
        let width = usize::from(area.width.min(CARD_WIDTH));
        let rows = cards(snapshot, &self.sim, width);
        let height = usize::from(area.height);
        // Scrolls so the selected dwarf stays in view.
        let last = self
            .selected
            .and_then(|s| rows.iter().rposition(|(slot, _)| *slot == Some(s)))
            .unwrap_or(0);
        let top = (last + 1)
            .saturating_sub(height)
            .min(rows.len().saturating_sub(height));
        for (offset, (slot, row)) in rows.iter().skip(top).take(height).enumerate() {
            let line = Rect::new(area.x, area.y + offset as u16, area.width, 1);
            let mut style = Style::default();
            if slot.is_some() && *slot == self.selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            buf.set_stringn(line.x, line.y, row, usize::from(line.width), style);
            if let Some(slot) = slot {
                hits.push(line, Hit::Row(*slot as usize));
            }
        }
    }
}
