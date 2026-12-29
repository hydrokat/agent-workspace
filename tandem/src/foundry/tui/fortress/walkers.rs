//! Where each agent is on the floor, and how it walks there. The store decides who
//! is where; walking only shows it, so no work ever waits for a walk.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use super::cave::{CaveMap, Point};
use super::floor6::{FoundryRoom, room_for_slot};
use super::pathfind::{NormPoint, corridor_waypoints};
use crate::foundry::orchestrator::staffing::is_idle;
use crate::foundry::store::models::{AgentSlot, SlotStatus};
use crate::foundry::tui::app::Snapshot;

pub(super) const MAX_TRAIL_CELLS: usize = 8;
const STEP: Duration = Duration::from_millis(250);
const TILES_PER_SECOND: f32 = 22.0;
const SHORTEST_WALK_SECS: f32 = 1.2;
const LONGEST_WALK_SECS: f32 = 4.5;
/// How far apart the dots of a trail are, as a share of the map.
const TRAIL_GAP: f32 = 0.015;
/// How long a despawned agent is still shown leaving.
const FAREWELL_SECS: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Room(FoundryRoom),
    /// Idle outside, at this waiting place; `None` when all of them are taken.
    Surface(Option<usize>),
}

#[derive(Debug, Clone)]
pub struct AgentMotion {
    pub to: Place,
    pub progress: f32,
    pub position: NormPoint,
    pub trail: VecDeque<NormPoint>,
    route: Vec<NormPoint>,
    seconds: f32,
}

impl AgentMotion {
    fn standing(to: Place, position: NormPoint) -> Self {
        Self {
            to,
            progress: 1.0,
            position,
            trail: VecDeque::new(),
            route: vec![position],
            seconds: SHORTEST_WALK_SECS,
        }
    }

    fn walking(to: Place, route: Vec<NormPoint>, seconds: f32) -> Self {
        Self {
            to,
            progress: 0.0,
            position: route[0],
            trail: VecDeque::new(),
            route,
            seconds,
        }
    }

    pub fn in_transit(&self) -> bool {
        self.progress < 1.0
    }

    fn arrive(&mut self) {
        self.progress = 1.0;
        self.trail.clear();
        if let Some(&last) = self.route.last() {
            self.position = last;
        }
    }

    fn advance(&mut self, dt: Duration) {
        if !self.in_transit() {
            return;
        }
        let moved = self.trail.front().is_none_or(|last| {
            (last.x - self.position.x).abs() + (last.y - self.position.y).abs() > TRAIL_GAP
        });
        if moved {
            self.trail.push_front(self.position);
            self.trail.truncate(MAX_TRAIL_CELLS);
        }
        self.progress = (self.progress + dt.as_secs_f32() / self.seconds).min(1.0);
        self.position = sample_polyline(&self.route, self.progress);
        if !self.in_transit() {
            self.arrive();
        }
    }
}

/// A despawned agent on its way out of sight.
#[derive(Debug, Clone)]
pub struct Farewell {
    pub position: NormPoint,
    left_secs: f32,
}

#[derive(Debug, Clone, Default)]
pub struct Floor6Animator {
    motions: BTreeMap<u32, AgentMotion>,
    farewells: BTreeMap<u32, Farewell>,
    cave: Option<CaveMap>,
    size: (u16, u16),
    /// The agents that were there when the dashboard opened are placed, not walked in.
    primed: bool,
    pub reduced_motion: bool,
}

/// Despawned for idling: gone from the floor. One the user dismissed is listed in
/// its room.
pub fn is_despawned(slot: &AgentSlot) -> bool {
    slot.status == SlotStatus::TerminatedQuarters && slot.despawned_at.is_some()
}

pub fn is_dismissed(slot: &AgentSlot) -> bool {
    slot.status == SlotStatus::TerminatedQuarters && slot.despawned_at.is_none()
}

/// Idle agents wait outside; the Guildmaster never leaves.
pub fn waits_outside(slot: &AgentSlot) -> bool {
    is_idle(slot)
}

impl Floor6Animator {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            reduced_motion,
            ..Self::default()
        }
    }

    pub fn cave(&self) -> Option<&CaveMap> {
        self.cave.as_ref()
    }

    /// Lays the floor out for a map of this size. Walkers carry on from where they are.
    pub fn fit(&mut self, width: u16, height: u16) {
        if self.size == (width, height) {
            return;
        }
        self.size = (width, height);
        self.cave = CaveMap::build(width, height);
        let motions = std::mem::take(&mut self.motions);
        let mut taken = BTreeSet::new();
        for (slot, motion) in motions {
            let to = match motion.to {
                Place::Surface(_) => self.waiting_place(&mut taken),
                room => room,
            };
            let next = if motion.in_transit() {
                self.walk(motion.position, to)
            } else {
                AgentMotion::standing(to, self.position_at(to))
            };
            self.motions.insert(slot, next);
        }
    }

    fn waiting_place(&self, taken: &mut BTreeSet<usize>) -> Place {
        let Some(cave) = &self.cave else {
            return Place::Surface(None);
        };
        let free = (0..cave.waits.len()).find(|place| !taken.contains(place));
        taken.extend(free);
        Place::Surface(free)
    }

    pub fn sync_snapshot(&mut self, snapshot: &Snapshot) {
        let mut taken: BTreeSet<usize> = snapshot
            .slots
            .values()
            .filter(|slot| waits_outside(slot))
            .filter_map(|slot| match self.motions.get(&slot.slot_index)?.to {
                Place::Surface(place) => place,
                Place::Room(_) => None,
            })
            .collect();
        let mut present = BTreeSet::new();
        for slot in snapshot.slots.values() {
            if slot.status == SlotStatus::TerminatedQuarters {
                if let Some(motion) = self.motions.remove(&slot.slot_index)
                    && is_despawned(slot)
                    && !self.reduced_motion
                    && self.cave.is_some()
                {
                    self.farewells.insert(
                        slot.slot_index,
                        Farewell {
                            position: motion.position,
                            left_secs: FAREWELL_SECS,
                        },
                    );
                }
                continue;
            }
            present.insert(slot.slot_index);
            self.farewells.remove(&slot.slot_index);
            self.send(slot, &mut taken);
        }
        self.motions.retain(|slot, _| present.contains(slot));
        self.primed = true;
    }

    fn send(&mut self, slot: &AgentSlot, taken: &mut BTreeSet<usize>) {
        let known = self.motions.get(&slot.slot_index);
        let outside = waits_outside(slot);
        let to = match known.map(|motion| motion.to) {
            Some(Place::Surface(Some(place))) if outside => Place::Surface(Some(place)),
            _ if outside => self.waiting_place(taken),
            _ => Place::Room(room_for_slot(slot)),
        };
        let from = match known {
            Some(motion) if motion.to == to => return,
            Some(motion) => Some(motion.position),
            None if self.primed => self.cave.as_ref().map(|cave| norm(cave, cave.arrival())),
            None => None,
        };
        let next = match from {
            Some(from) if !self.reduced_motion => self.walk(from, to),
            _ => AgentMotion::standing(to, self.position_at(to)),
        };
        self.motions.insert(slot.slot_index, next);
    }

    /// Where an agent at `place` stands: a room's door, or its waiting place.
    fn position_at(&self, place: Place) -> NormPoint {
        match (&self.cave, place) {
            (Some(cave), place) => norm(cave, tile_of(cave, place)),
            (None, Place::Room(room)) => corridor_waypoints(room as usize, room as usize)[0],
            (None, Place::Surface(_)) => NormPoint { x: 0.5, y: 0.0 },
        }
    }

    fn walk(&self, from: NormPoint, to: Place) -> AgentMotion {
        let Some(cave) = &self.cave else {
            return self.walk_boxes(from, to);
        };
        let start = cave.nearest_walkable(denorm(cave, from));
        let route: Vec<NormPoint> = cave
            .route(start, tile_of(cave, to))
            .into_iter()
            .map(|tile| norm(cave, tile))
            .collect();
        if route.len() < 2 {
            return AgentMotion::standing(to, self.position_at(to));
        }
        let seconds =
            (route.len() as f32 / TILES_PER_SECOND).clamp(SHORTEST_WALK_SECS, LONGEST_WALK_SECS);
        AgentMotion::walking(to, route, seconds)
    }

    /// Small panes have no caves: the walk follows the straight corridor.
    fn walk_boxes(&self, from: NormPoint, to: Place) -> AgentMotion {
        let Place::Room(room) = to else {
            return AgentMotion::standing(to, self.position_at(to));
        };
        let nearest = FoundryRoom::ALL
            .into_iter()
            .min_by(|a, b| {
                let far = |room: FoundryRoom| {
                    let at = corridor_waypoints(room as usize, room as usize)[0];
                    (at.x - from.x).powi(2) + (at.y - from.y).powi(2)
                };
                far(*a).total_cmp(&far(*b))
            })
            .unwrap_or(room);
        let mut route = corridor_waypoints(nearest as usize, room as usize);
        if route.len() < 2 {
            return AgentMotion::standing(to, self.position_at(to));
        }
        route[0] = from;
        AgentMotion::walking(to, route, 3.0)
    }

    pub fn advance(&mut self, dt: Duration) {
        for motion in self.motions.values_mut() {
            if self.reduced_motion {
                motion.arrive();
            } else {
                motion.advance(dt);
            }
        }
        self.farewells.retain(|_, farewell| {
            farewell.left_secs -= dt.as_secs_f32();
            farewell.left_secs > 0.0
        });
    }

    pub fn step(&mut self) {
        self.advance(STEP);
    }

    pub fn motion(&self, slot_index: u32) -> Option<&AgentMotion> {
        self.motions.get(&slot_index)
    }

    pub fn farewells(&self) -> impl Iterator<Item = (u32, &Farewell)> {
        self.farewells.iter().map(|(slot, bye)| (*slot, bye))
    }
}

fn tile_of(cave: &CaveMap, place: Place) -> Point {
    match place {
        Place::Room(room) => cave.entries[room as usize],
        Place::Surface(Some(wait)) => cave.waits.get(wait).copied().unwrap_or(cave.arrival()),
        Place::Surface(None) => cave.arrival(),
    }
}

fn norm(cave: &CaveMap, (x, y): Point) -> NormPoint {
    NormPoint {
        x: f32::from(x) / f32::from(cave.width - 1),
        y: f32::from(y) / f32::from(cave.height - 1),
    }
}

/// The map tile a position falls on.
pub fn denorm(cave: &CaveMap, at: NormPoint) -> Point {
    (
        (at.x.clamp(0.0, 1.0) * f32::from(cave.width - 1)).round() as u16,
        (at.y.clamp(0.0, 1.0) * f32::from(cave.height - 1)).round() as u16,
    )
}

fn sample_polyline(points: &[NormPoint], t: f32) -> NormPoint {
    let Some(&last) = points.last() else {
        return NormPoint { x: 0.5, y: 0.5 };
    };
    if points.len() == 1 || t >= 1.0 {
        return last;
    }
    let scaled = t.max(0.0) * (points.len() - 1) as f32;
    let idx = (scaled.floor() as usize).min(points.len() - 2);
    let rest = scaled - idx as f32;
    let (a, b) = (points[idx], points[idx + 1]);
    NormPoint {
        x: a.x + (b.x - a.x) * rest,
        y: a.y + (b.y - a.y) * rest,
    }
}
