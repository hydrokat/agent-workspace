//! Where each dwarf is, where it is going and what it is doing there. It reads the
//! screen's snapshot and keeps nothing that costs a token.

use std::collections::{BTreeMap, VecDeque};

use super::map::{Map, Point, RoomId};
use super::pathfind::find_path;
use crate::foundry::store::models::{AgentSlot, PrState, SlotStatus, VcsProvider};
use crate::foundry::tui::activities::schema::ActivityRoom;
use crate::foundry::tui::activities::{Library, Performance, Tokens, hydrate};
use crate::foundry::tui::app::Snapshot;
use crate::foundry::tui::personas::{DwarfMood, compute_mood};

/// Tiles walked in one tick.
const STRIDE: usize = 2;
/// How long a woken dwarf stretches before setting out.
const STRETCH_TICKS: u32 = 24;
const ROWS_PER_SEAT: u16 = 2;
pub const SEAT_WIDTH: u16 = 36;

/// The pull or merge request a slot's task has open.
pub fn carried(slot: &AgentSlot, snapshot: &Snapshot) -> Option<VcsProvider> {
    let task = slot.current_task.as_ref()?;
    snapshot
        .prs
        .values()
        .find(|pr| pr.state == PrState::Open && pr.task.as_ref() == Some(task))
        .map(|pr| pr.provider)
}

fn working_room(slot: &AgentSlot, snapshot: &Snapshot) -> RoomId {
    match slot.tech_role.as_str() {
        "orchestrator" => RoomId::Hall,
        "planner" => RoomId::Archives,
        role if role.starts_with("integrator") => RoomId::Anvil,
        _ if carried(slot, snapshot).is_some() => RoomId::Anvil,
        _ => RoomId::Forges,
    }
}

/// The room a slot belongs in. A waking dwarf ends up where it will work.
pub fn room_for(slot: &AgentSlot, snapshot: &Snapshot) -> RoomId {
    match slot.status {
        SlotStatus::IdlePub => RoomId::Pub,
        SlotStatus::TerminatedQuarters => RoomId::Quarters,
        SlotStatus::Working
        | SlotStatus::BlockedUser
        | SlotStatus::PausedHotfix
        | SlotStatus::Error
        | SlotStatus::WakingUp => working_room(slot, snapshot),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waking {
    Stretching(u32),
    ToHall,
    Done,
}

#[derive(Debug, Clone)]
pub struct Dwarf {
    pub position: Point,
    path: VecDeque<Point>,
    pub room: RoomId,
    pub seat: Option<Point>,
    waking: Waking,
    pub performance: Option<Performance>,
    was_blocked: bool,
    status: SlotStatus,
    draws: u64,
}

impl Dwarf {
    pub fn walking(&self) -> bool {
        !self.path.is_empty()
    }

    /// Where it was sent, with nothing left of waking up.
    pub fn arrived(&self) -> bool {
        self.waking == Waking::Done && !self.walking()
    }

    pub fn stretching(&self) -> bool {
        matches!(self.waking, Waking::Stretching(_))
    }
}

/// A repeatable stand-in for chance.
fn scramble(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Seats fill a room top to bottom, in columns where it is wide enough.
fn seats(map: &Map, room: RoomId) -> Vec<Point> {
    let rect = map.room(room);
    let (inner_w, inner_h) = (rect.width - 2, rect.height - 2);
    let columns = (inner_w / SEAT_WIDTH).max(1);
    let rows = inner_h / ROWS_PER_SEAT;
    (0..columns)
        .flat_map(|column| {
            (0..rows).map(move |row| {
                (
                    rect.x + 1 + column * (inner_w / columns),
                    rect.y + 1 + row * ROWS_PER_SEAT,
                )
            })
        })
        .collect()
}

#[derive(Debug, Default)]
pub struct Sim {
    pub dwarves: BTreeMap<u32, Dwarf>,
    library: Library,
    reduced_motion: bool,
    /// Plain characters in place of glyphs and sprites.
    pub(super) ascii: bool,
}

impl Sim {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            reduced_motion,
            ..Self::default()
        }
    }

    pub fn set_library(&mut self, library: Library) {
        self.library = library;
        for dwarf in self.dwarves.values_mut() {
            dwarf.performance = None;
        }
    }

    /// Walks a dwarf towards `to`, or puts it there when there is no walking to do.
    fn send(dwarf: &mut Dwarf, map: &Map, to: Point, at_once: bool) {
        dwarf.path.clear();
        let path = (!at_once)
            .then(|| find_path(map, dwarf.position, to))
            .flatten();
        match path {
            Some(path) => dwarf.path = path.into(),
            None => dwarf.position = to,
        }
    }

    /// Gives every slot its room and seat. `placed` puts dwarves straight into
    /// their seats: the first frame, and after a resize.
    pub fn sync(&mut self, snapshot: &Snapshot, map: &Map, placed: bool) {
        let mut slots: Vec<&AgentSlot> = snapshot.slots.values().collect();
        slots.sort_by_key(|slot| slot.slot_index);
        self.dwarves
            .retain(|index, _| slots.iter().any(|slot| slot.slot_index == *index));
        let at_once = placed || self.reduced_motion;
        let mut taken: BTreeMap<RoomId, usize> = BTreeMap::new();

        for slot in slots {
            let destination = room_for(slot, snapshot);
            let new = !self.dwarves.contains_key(&slot.slot_index);
            let dwarf = self
                .dwarves
                .entry(slot.slot_index)
                .or_insert_with(|| Dwarf {
                    position: map.entrance(destination),
                    path: VecDeque::new(),
                    room: destination,
                    seat: None,
                    waking: Waking::Done,
                    performance: None,
                    was_blocked: false,
                    status: slot.status,
                    draws: u64::from(slot.slot_index),
                });
            if dwarf.status != slot.status {
                dwarf.was_blocked = dwarf.status == SlotStatus::BlockedUser;
                dwarf.waking = if slot.status == SlotStatus::WakingUp && !self.reduced_motion {
                    Waking::Stretching(STRETCH_TICKS)
                } else {
                    Waking::Done
                };
                dwarf.status = slot.status;
                dwarf.performance = None;
            }
            let room = match dwarf.waking {
                Waking::Stretching(_) => RoomId::Quarters,
                Waking::ToHall => RoomId::Hall,
                Waking::Done => destination,
            };
            let index = taken.entry(room).or_default();
            let seat = seats(map, room).get(*index).copied();
            *index += 1;

            let moved = new || placed || dwarf.room != room || dwarf.seat != seat;
            dwarf.room = room;
            dwarf.seat = seat;
            if moved {
                let to = seat.unwrap_or_else(|| map.entrance(room));
                Self::send(dwarf, map, to, at_once || new);
            }
        }
    }

    fn walk(&mut self) {
        for dwarf in self.dwarves.values_mut() {
            for _ in 0..STRIDE {
                if let Some(next) = dwarf.path.pop_front() {
                    dwarf.position = next;
                }
            }
            dwarf.waking = match dwarf.waking {
                Waking::Stretching(0) => Waking::ToHall,
                Waking::Stretching(left) => Waking::Stretching(left - 1),
                Waking::ToHall if dwarf.path.is_empty() && dwarf.room == RoomId::Hall => {
                    Waking::Done
                }
                other => other,
            };
        }
    }

    /// Starts and advances the idle activities: one each in Quarters, shared by
    /// pairs in the pub.
    fn perform(&mut self) {
        for (room, activity, group) in [
            (RoomId::Quarters, ActivityRoom::Quarters, 1),
            (RoomId::Pub, ActivityRoom::Pub, 2),
        ] {
            let present: Vec<u32> = self
                .dwarves
                .iter()
                .filter(|(_, d)| d.room == room && !d.walking() && !d.stretching())
                .map(|(index, _)| *index)
                .collect();
            for party in present.chunks(group) {
                let lead = party[0];
                let finished = match self
                    .dwarves
                    .get_mut(&lead)
                    .and_then(|d| d.performance.as_mut())
                {
                    Some(performance) => {
                        performance.script().participants as usize > party.len()
                            || performance.tick()
                    }
                    None => true,
                };
                for follower in &party[1..] {
                    if let Some(dwarf) = self.dwarves.get_mut(follower) {
                        dwarf.performance = None;
                    }
                }
                if !finished {
                    continue;
                }
                let Some(dwarf) = self.dwarves.get_mut(&lead) else {
                    continue;
                };
                dwarf.draws = dwarf.draws.wrapping_add(1);
                let draw = scramble(dwarf.draws.wrapping_mul(31).wrapping_add(u64::from(lead)));
                dwarf.performance = self
                    .library
                    .pick(activity, party.len() as u32, draw)
                    .map(|script| Performance::new(script.clone(), scramble(draw)));
            }
        }
    }

    pub fn tick(&mut self) {
        self.walk();
        self.perform();
    }

    /// The two slots talking together that `index` is one of, leader first.
    fn pair_of(&self, index: u32) -> Option<(u32, u32)> {
        let room = self.dwarves.get(&index)?.room;
        if room != RoomId::Pub {
            return None;
        }
        let present: Vec<u32> = self
            .dwarves
            .iter()
            .filter(|(_, d)| d.room == room && !d.walking() && !d.stretching())
            .map(|(index, _)| *index)
            .collect();
        let at = present.iter().position(|&i| i == index)?;
        let first = at - at % 2;
        Some((present[first], *present.get(first + 1)?))
    }

    /// The sprite of an activity under way for this dwarf.
    pub fn sprite(&self, index: u32) -> Option<String> {
        let lead = self.pair_of(index).map_or(index, |(lead, _)| lead);
        let performance = self.dwarves.get(&lead)?.performance.as_ref()?;
        if self.reduced_motion {
            return performance.current().frames.first().cloned();
        }
        Some(performance.frame().to_string())
    }

    pub fn mood(&self, slot: &AgentSlot, snapshot: &Snapshot) -> DwarfMood {
        let retries = slot
            .current_task
            .as_ref()
            .or(slot.last_task.as_ref())
            .and_then(|task| snapshot.tasks.get(task))
            .map_or(0, |task| task.retry_count);
        let was_blocked = self
            .dwarves
            .get(&slot.slot_index)
            .is_some_and(|d| d.was_blocked);
        compute_mood(retries, slot.prs_merged, was_blocked)
    }

    /// What this dwarf is saying right now.
    pub fn speech(&self, slot: &AgentSlot, snapshot: &Snapshot) -> Option<String> {
        let dwarf = self.dwarves.get(&slot.slot_index)?;
        if dwarf.stretching() {
            return Some("☀ Time to forge!".to_string());
        }
        let pair = self.pair_of(slot.slot_index);
        let lead = pair.map_or(slot.slot_index, |(lead, _)| lead);
        let performance = self.dwarves.get(&lead)?.performance.as_ref()?;
        let speaks_now = match performance.script().participants {
            1 => true,
            _ => (lead != slot.slot_index) == (performance.speaker() == 1),
        };
        if !speaks_now {
            return None;
        }
        let mood = self.mood(slot, snapshot);
        let step = performance.current();
        let template = step.mood_bubble(mood).or(step.bubble.as_deref())?;
        let task = slot
            .last_task
            .as_ref()
            .and_then(|task| snapshot.tasks.get(task));
        let other = pair
            .map(|(lead, second)| {
                if lead == slot.slot_index {
                    second
                } else {
                    lead
                }
            })
            .and_then(|index| snapshot.slots.values().find(|s| s.slot_index == index));
        let tokens = Tokens {
            dwarf_name: slot.dwarf_name.clone(),
            other_dwarf: other.map_or_else(
                || "friend".to_string(),
                |s| {
                    s.dwarf_name
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string()
                },
            ),
            dwarf_role: slot.dwarf_role.clone(),
            tech_role: slot.tech_role.clone(),
            last_task: task.map_or_else(|| "nothing yet".to_string(), |t| t.code.clone()),
            retry_count: task.map_or(0, |t| t.retry_count),
            prs_merged: slot.prs_merged,
            mood,
        };
        Some(hydrate(template, &tokens))
    }
}
