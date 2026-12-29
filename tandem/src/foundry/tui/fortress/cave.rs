//! The cave fortress floor: a surface strip, a gate, six caverns and the tunnels
//! that join them, carved out of rock. The same size always gives the same map.

use std::collections::VecDeque;

use ratatui::layout::Rect;

pub type Point = (u16, u16);

pub const ROOMS: usize = 6;
pub const MIN_WIDTH: u16 = 66;
pub const MIN_HEIGHT: u16 = 20;
/// Larger panes get this map, centred by the caller.
pub const MAX_WIDTH: u16 = 260;
pub const MAX_HEIGHT: u16 = 90;
/// Columns an agent waiting on the surface needs for its label.
pub const WAIT_WIDTH: u16 = 18;

const SEED: u32 = 0x5eed_f0e6;
const UPPER: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    Rock,
    Grass,
    Tree,
    Trail,
    Ridge,
    Tower,
    Tunnel,
    Rail,
    Wall(u8),
    Floor(u8),
    Prop(u8),
    /// Under a room's text panel: never walked on.
    Panel(u8),
    Lava,
}

impl Tile {
    pub fn walkable(self) -> bool {
        matches!(
            self,
            Self::Grass | Self::Trail | Self::Tunnel | Self::Floor(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaveMap {
    pub width: u16,
    pub height: u16,
    /// The surface's rows, from the top.
    pub surface: u16,
    pub gate: Point,
    /// Where each room's text goes, borders included.
    pub panels: [Rect; ROOMS],
    /// Each cavern's bounds.
    pub caverns: [Rect; ROOMS],
    /// The tile where an agent enters or leaves each room.
    pub entries: [Point; ROOMS],
    /// Where idle agents stand, the nearest to the gate first.
    pub waits: Vec<Point>,
    /// The middle of the main tunnel, where its name goes.
    pub corridor: Point,
    /// The main tunnel from end to end, one tile per column.
    pub track: Vec<Point>,
    tiles: Vec<Tile>,
}

/// A fixed pseudo-random number for a tile.
pub fn scatter(x: u16, y: u16, salt: u32) -> u32 {
    let mut n = SEED ^ salt.wrapping_mul(0x9e37_79b9) ^ (u32::from(x) << 16) ^ u32::from(y);
    n = (n ^ (n >> 15)).wrapping_mul(0x85eb_ca6b);
    n = (n ^ (n >> 13)).wrapping_mul(0xc2b2_ae35);
    n ^ (n >> 16)
}

/// Smooth noise in `-1.0..=1.0` along a line.
fn drift(at: u16, period: u16, salt: u32) -> f32 {
    let knot = |k: u16| (scatter(k, 0, salt) % 2001) as f32 / 1000.0 - 1.0;
    let (k, rest) = (at / period, f32::from(at % period) / f32::from(period));
    let eased = rest * rest * (3.0 - 2.0 * rest);
    knot(k) + (knot(k + 1) - knot(k)) * eased
}

impl CaveMap {
    /// `None` when the pane is too small for caverns.
    pub fn build(width: u16, height: u16) -> Option<Self> {
        if width < MIN_WIDTH || height < MIN_HEIGHT {
            return None;
        }
        let (width, height) = (width.min(MAX_WIDTH), height.min(MAX_HEIGHT));
        let surface = (height / 6).clamp(3, 8);
        let band = (height / 6).clamp(3, 9);
        let rooms = height - surface - 1 - band;
        let (upper, lower) = (rooms / 2, rooms - rooms / 2);
        let shaft = if width >= 100 { 8 } else { 5 };
        let across = width - shaft;
        let first = across * 36 / 100;
        let second = (across - first) / 2;
        let top = surface + 1;
        let below = top + upper + band;
        let left = (width * 35 / 100, width * 31 / 100);
        let settle = |room: usize, cell: Rect| {
            let slack = cell.height.saturating_sub(11).min(3);
            let drop = [1, 0, 2, 2, 0, 1][room].min(slack);
            Rect::new(cell.x, cell.y + drop, cell.width, cell.height - drop)
        };
        let caverns = [
            settle(0, Rect::new(0, top, first, upper)),
            settle(1, Rect::new(first + shaft, top, second, upper)),
            settle(
                2,
                Rect::new(first + shaft + second, top, across - first - second, upper),
            ),
            settle(3, Rect::new(0, below, left.0, lower)),
            settle(4, Rect::new(left.0, below, left.1, lower)),
            settle(
                5,
                Rect::new(left.0 + left.1, below, width - left.0 - left.1, lower),
            ),
        ];
        let gate = (first + shaft / 2, surface);
        let mut map = Self {
            width,
            height,
            surface,
            gate,
            panels: [Rect::default(); ROOMS],
            caverns,
            entries: [(0, 0); ROOMS],
            waits: Vec::new(),
            corridor: (0, 0),
            track: Vec::new(),
            tiles: vec![Tile::Rock; usize::from(width) * usize::from(height)],
        };
        map.lay_surface();
        for room in 0..ROOMS {
            map.carve_cavern(room);
        }
        map.carve_tunnels(top + upper, band);
        map.place_props();
        map.flood_forge();
        map.lay_rails();
        map.place_waits();
        Some(map)
    }

    fn index(&self, (x, y): Point) -> usize {
        usize::from(y) * usize::from(self.width) + usize::from(x)
    }

    pub fn tile(&self, (x, y): Point) -> Tile {
        if x < self.width && y < self.height {
            self.tiles[self.index((x, y))]
        } else {
            Tile::Rock
        }
    }

    fn set(&mut self, at: Point, tile: Tile) {
        if at.0 < self.width && at.1 < self.height {
            let index = self.index(at);
            self.tiles[index] = tile;
        }
    }

    fn lay_surface(&mut self) {
        let (gx, gy) = self.gate;
        for y in 0..self.surface {
            for x in 0..self.width {
                let edge = x.min(self.width - 1 - x);
                let woods = 5 + scatter(0, y, 11) as u16 % 6;
                let tree = if y == 1 {
                    false
                } else if edge < woods {
                    scatter(x, y, 12) % 10 < 6
                } else {
                    scatter(x, y, 12).is_multiple_of(40)
                };
                self.set((x, y), if tree { Tile::Tree } else { Tile::Grass });
            }
        }
        for x in 0..self.width {
            self.set((x, self.surface), Tile::Ridge);
            let hump = drift(x, 9, 13) > 0.25 && x.abs_diff(gx) > 6;
            if hump {
                self.set((x, self.surface - 1), Tile::Ridge);
            }
        }
        for y in 0..=gy {
            for x in gx - 1..=gx + 1 {
                self.set((x, y), Tile::Trail);
            }
        }
        for x in [gx - 4, gx - 3, gx - 2, gx + 2, gx + 3, gx + 4] {
            self.set((x, gy), Tile::Tower);
            self.set((x, gy - 1), Tile::Tower);
        }
    }

    fn carve_cavern(&mut self, room: usize) {
        let cell = self.caverns[room];
        let thick = if cell.width >= 28 { 2 } else { 1 };
        let margin = thick + 1 + u16::from(cell.width >= 40) * 3;
        let spare = cell.height.saturating_sub(8).min(6);
        let above = if room < UPPER {
            spare / 2
        } else {
            spare - spare / 2
        };
        let panel = Rect::new(
            cell.x + margin,
            cell.y + 1 + above,
            cell.width - 2 * margin,
            cell.height - 2 - spare,
        );
        self.panels[room] = panel;
        let mut spans = Vec::with_capacity(usize::from(cell.height));
        for y in cell.y..cell.bottom() {
            let t = (f32::from(y - cell.y) + 0.5) / f32::from(cell.height) * 2.0 - 1.0;
            let half = f32::from(cell.width) / 2.0;
            let bulge = half * (1.0 - t.abs().powi(3)).max(0.0).powf(0.45);
            let salt = 20 + room as u32 * 2;
            let sway = f32::from(cell.width) / 14.0;
            let edge = |salt: u32| bulge - sway * (1.0 + drift(y, 2, salt)) / 2.0;
            let mid = f32::from(cell.x) + half;
            let mut left = (mid - edge(salt)).max(f32::from(cell.x)) as u16;
            let mut right = ((mid + edge(salt + 1)) as u16).min(cell.right());
            if y + 1 >= panel.y && y <= panel.bottom() {
                left = left.min(panel.x - thick - 1);
                right = right.max(panel.right() + thick + 1);
            }
            spans.push((left.min(panel.x + 2), right.max(panel.right() - 2)));
        }
        let inside = |x: i32, y: i32| {
            let row = y - i32::from(cell.y);
            usize::try_from(row)
                .ok()
                .and_then(|row| spans.get(row))
                .is_some_and(|(l, r)| x >= i32::from(*l) && x < i32::from(*r))
        };
        for y in cell.y..cell.bottom() {
            for x in cell.x..cell.right() {
                let (cx, cy) = (i32::from(x), i32::from(y));
                if !inside(cx, cy) {
                    continue;
                }
                let reach = i32::from(thick);
                let open = (-reach..=reach).all(|dx| inside(cx + dx, cy))
                    && inside(cx, cy - 1)
                    && inside(cx, cy + 1);
                let tile = if panel.contains((x, y).into()) {
                    Tile::Panel(room as u8)
                } else if open {
                    Tile::Floor(room as u8)
                } else {
                    Tile::Wall(room as u8)
                };
                self.set((x, y), tile);
            }
        }
    }

    fn carve_tunnels(&mut self, band_top: u16, band: u16) {
        let sway = f32::from(band - 3) / 2.0;
        let middle = band_top + band / 2;
        let line = |x: u16| {
            let bend = drift(x, 7, 40) * 1.6 * sway;
            (f32::from(middle) + bend.clamp(-sway, sway)).round() as u16
        };
        let wide = u16::from(self.width >= 100);
        let mut doors = [0u16; ROOMS];
        for (room, door) in doors.iter_mut().enumerate() {
            let panel = self.panels[room];
            let lean = i32::from(panel.width / 5) * [1, -1, 0, 1, -1, 0][room];
            *door = (i32::from(panel.x + panel.width / 2) + lean) as u16;
            let (from, to) = if room < UPPER {
                (panel.bottom(), line(*door))
            } else {
                (line(*door), panel.y - 1)
            };
            for y in from..=to {
                for x in *door..=*door + wide {
                    if matches!(self.tile((x, y)), Tile::Rock | Tile::Wall(_)) {
                        self.set((x, y), Tile::Tunnel);
                    }
                }
            }
            self.entries[room] = (*door, if room < UPPER { from } else { to });
        }
        let (gx, gy) = self.gate;
        let first = doors.iter().copied().min().unwrap_or(gx).min(gx);
        let last = doors.iter().copied().max().unwrap_or(gx).max(gx) + wide;
        let mut previous = line(first);
        for x in first..=last {
            let y = line(x);
            for step in y.min(previous)..=y.max(previous) {
                self.set((x, step), Tile::Tunnel);
            }
            previous = y;
        }
        let bend = if wide == 1 { 1.9 } else { 0.0 };
        let mut previous = gx;
        for y in gy + 1..=line(gx) {
            let x = if y >= line(gx) || y == gy + 1 {
                gx
            } else {
                (f32::from(gx) + drift(y, 3, 41) * bend).round() as u16
            };
            for step in x.min(previous)..=x.max(previous) + wide {
                if matches!(self.tile((step, y)), Tile::Rock) {
                    self.set((step, y), Tile::Tunnel);
                }
            }
            previous = x;
        }
        let centre = self.width / 2;
        self.corridor = (centre, line(centre));
        self.track = (first..=last).map(|x| (x, line(x))).collect();
    }

    /// Furniture stands on floor that no walk from the gate to a room crosses.
    fn place_props(&mut self) {
        let mut kept = vec![false; self.tiles.len()];
        for room in 0..ROOMS {
            for at in self.route(self.gate, self.entries[room]) {
                let index = self.index(at);
                kept[index] = true;
            }
        }
        for y in 0..self.height {
            for x in 0..self.width {
                let Tile::Floor(room) = self.tile((x, y)) else {
                    continue;
                };
                let panel = self.panels[usize::from(room)];
                let beside = y >= panel.y && y < panel.bottom();
                let rate = if beside { 9 } else { 4 };
                if !kept[self.index((x, y))] && scatter(x / 2, y, 50).is_multiple_of(rate) {
                    self.set((x, y), Tile::Prop(room));
                }
            }
        }
    }

    /// Lava runs around the Forge, where there is only rock.
    fn flood_forge(&mut self) {
        let cell = self.caverns[0];
        let mut lava = Vec::new();
        for y in cell.y..(cell.bottom() + 1).min(self.height) {
            for x in 0..cell.right() {
                if self.tile((x, y)) != Tile::Rock {
                    continue;
                }
                let near = (-3i32..=3).any(|dx| {
                    let x = i32::from(x) + dx;
                    x >= 0 && self.tile((x as u16, y)) == Tile::Wall(0)
                }) || self.tile((x, y + 1)) == Tile::Wall(0);
                if near {
                    lava.push((x, y));
                }
            }
        }
        for at in lava {
            self.set(at, Tile::Lava);
        }
    }

    fn lay_rails(&mut self) {
        let mut rails = Vec::new();
        for y in self.surface + 1..self.height {
            for x in 0..self.width {
                if matches!(self.tile((x, y)), Tile::Rock | Tile::Lava)
                    && around((x, y)).any(|at| self.tile(at) == Tile::Tunnel)
                {
                    rails.push((x, y));
                }
            }
        }
        for at in rails {
            self.set(at, Tile::Rail);
        }
    }

    fn place_waits(&mut self) {
        let gx = self.gate.0;
        let step = WAIT_WIDTH + 1;
        let mut waits = Vec::new();
        for y in 1..self.surface - 1 {
            let shift = (y % 2) * 3;
            let mut x = gx + 6 + shift;
            while x + WAIT_WIDTH < self.width - 2 {
                waits.push((x, y));
                x += step;
            }
            let mut end = gx - 5;
            while end >= WAIT_WIDTH + 2 + shift {
                waits.push((end - WAIT_WIDTH - shift, y));
                end = end.saturating_sub(step);
            }
        }
        waits.sort_by_key(|(x, y)| (x.abs_diff(gx) / WAIT_WIDTH, self.surface - y, *x));
        for (x, y) in &waits {
            for x in *x..x + WAIT_WIDTH {
                self.set((x, *y), Tile::Grass);
            }
        }
        self.waits = waits;
    }

    /// The walkable tile closest to `from`, or the gate when there is none.
    pub fn nearest_walkable(&self, from: Point) -> Point {
        let start = (from.0.min(self.width - 1), from.1.min(self.height - 1));
        let mut seen = vec![false; self.tiles.len()];
        let mut open = VecDeque::from([start]);
        seen[self.index(start)] = true;
        while let Some(at) = open.pop_front() {
            if self.tile(at).walkable() {
                return at;
            }
            for next in beside(at) {
                if next.0 < self.width && next.1 < self.height && !seen[self.index(next)] {
                    seen[self.index(next)] = true;
                    open.push_back(next);
                }
            }
        }
        self.gate
    }

    /// Where agents come into view: the top of the trail to the gate.
    pub fn arrival(&self) -> Point {
        (self.gate.0, 0)
    }

    #[cfg(test)]
    fn reached_from(&self, from: Point) -> Vec<bool> {
        let mut seen = vec![false; self.tiles.len()];
        let mut open = vec![from];
        seen[self.index(from)] = true;
        while let Some(at) = open.pop() {
            for next in beside(at) {
                if self.tile(next).walkable() && !seen[self.index(next)] {
                    seen[self.index(next)] = true;
                    open.push(next);
                }
            }
        }
        seen
    }

    /// The tiles from `from` to `to`, both included; empty when there is no way.
    pub fn route(&self, from: Point, to: Point) -> Vec<Point> {
        if !self.tile(from).walkable() || !self.tile(to).walkable() {
            return Vec::new();
        }
        let mut came: Vec<Option<Point>> = vec![None; self.tiles.len()];
        came[self.index(to)] = Some(to);
        let mut open = VecDeque::from([to]);
        while let Some(at) = open.pop_front() {
            if at == from {
                break;
            }
            for next in beside(at) {
                if self.tile(next).walkable() && came[self.index(next)].is_none() {
                    came[self.index(next)] = Some(at);
                    open.push_back(next);
                }
            }
        }
        let mut path = Vec::new();
        let mut at = from;
        while let Some(next) = came[self.index(at)] {
            path.push(at);
            if at == to {
                return path;
            }
            at = next;
        }
        Vec::new()
    }
}

fn beside((x, y): Point) -> impl Iterator<Item = Point> {
    [
        (x.wrapping_sub(1), y),
        (x.saturating_add(1), y),
        (x, y.wrapping_sub(1)),
        (x, y.saturating_add(1)),
    ]
    .into_iter()
}

fn around((x, y): Point) -> impl Iterator<Item = Point> {
    (-1i32..=1).flat_map(move |dy| {
        (-1i32..=1).filter_map(move |dx| {
            let at = (i32::from(x) + dx, i32::from(y) + dy);
            ((dx, dy) != (0, 0) && at.0 >= 0 && at.1 >= 0).then_some((at.0 as u16, at.1 as u16))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every width with every third height, and the widest and tallest maps.
    fn every_size(check: impl Fn(u16, u16, &CaveMap) + Sync) {
        std::thread::scope(|scope| {
            for part in 0..4 {
                let check = &check;
                scope.spawn(move || {
                    for width in (MIN_WIDTH + part..=MAX_WIDTH).step_by(4) {
                        for height in (MIN_HEIGHT..=MAX_HEIGHT).step_by(3) {
                            check(width, height, &CaveMap::build(width, height).unwrap());
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn rooms_and_waiting_places_are_reachable_from_the_gate_at_every_size() {
        every_size(|width, height, map| {
            let reached = map.reached_from(map.gate);
            assert!(!map.waits.is_empty(), "{width}x{height}");
            for at in map.entries.iter().chain(&map.waits) {
                assert!(reached[map.index(*at)], "{width}x{height}: {at:?}");
            }
        });
    }

    #[test]
    fn panels_stay_apart_inside_their_caverns_and_hold_an_agent_list() {
        every_size(|width, height, map| {
            for (room, panel) in map.panels.iter().enumerate() {
                assert!(
                    panel.width >= 16 && panel.height >= 4,
                    "{width}x{height}: {panel:?}"
                );
                assert_eq!(panel.intersection(map.caverns[room]), *panel);
                assert!(panel.y > map.surface && panel.bottom() < height);
                for other in &map.caverns[room + 1..] {
                    assert!(!map.caverns[room].intersects(*other), "{width}x{height}");
                }
            }
        });
    }

    #[test]
    fn waiting_labels_never_overlap_each_other_or_the_way_to_the_gate() {
        every_size(|width, height, map| {
            for (i, (x, y)) in map.waits.iter().enumerate() {
                assert!(x + WAIT_WIDTH <= width, "{width}x{height}");
                assert!(x + WAIT_WIDTH < map.gate.0 - 1 || *x > map.gate.0 + 1);
                for (ox, oy) in &map.waits[i + 1..] {
                    assert!(y != oy || x.abs_diff(*ox) >= WAIT_WIDTH);
                }
            }
        });
    }

    #[test]
    fn a_route_joins_its_ends_one_walkable_tile_at_a_time() {
        let map = CaveMap::build(75, 29).unwrap();
        for entry in map.entries {
            let path = map.route(map.waits[0], entry);
            assert_eq!(path.first(), Some(&map.waits[0]));
            assert_eq!(path.last(), Some(&entry));
            assert!(path.contains(&map.gate));
            for pair in path.windows(2) {
                assert_eq!(
                    pair[0].0.abs_diff(pair[1].0) + pair[0].1.abs_diff(pair[1].1),
                    1
                );
            }
            assert!(path.iter().all(|at| map.tile(*at).walkable()));
        }
        assert!(map.route((0, map.height - 1), map.gate).is_empty());
        assert!(
            map.tile(map.nearest_walkable((0, map.height - 1)))
                .walkable()
        );
        assert_eq!(map.nearest_walkable(map.arrival()), map.arrival());
    }

    #[test]
    fn the_same_size_gives_the_same_map_and_small_panes_give_none() {
        assert_eq!(CaveMap::build(90, 30), CaveMap::build(90, 30));
        assert!(CaveMap::build(MIN_WIDTH - 1, 40).is_none());
        assert!(CaveMap::build(120, MIN_HEIGHT - 1).is_none());
        assert_eq!(CaveMap::build(900, 900).unwrap().width, MAX_WIDTH);
    }
}
