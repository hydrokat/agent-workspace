//! A* over the fortress floor, giving up after a fixed number of tiles so a frame
//! can never stall on it.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::map::{Map, Point};

pub const MAX_NODES: usize = 16_384;

fn distance(a: Point, b: Point) -> u32 {
    u32::from(a.0.abs_diff(b.0)) + u32::from(a.1.abs_diff(b.1))
}

fn neighbours((x, y): Point) -> [Option<Point>; 4] {
    [
        x.checked_sub(1).map(|x| (x, y)),
        x.checked_add(1).map(|x| (x, y)),
        y.checked_sub(1).map(|y| (x, y)),
        y.checked_add(1).map(|y| (x, y)),
    ]
}

/// The steps from `from` to `to`, `from` excluded. `None` when there is no way or
/// the search grew past [`MAX_NODES`].
pub fn find_path(map: &Map, from: Point, to: Point) -> Option<Vec<Point>> {
    if !map.walkable(from) || !map.walkable(to) {
        return None;
    }
    let mut came: HashMap<Point, (Point, u32)> = HashMap::new();
    came.insert(from, (from, 0));
    let mut open = BinaryHeap::from([Reverse((distance(from, to), 0u32, from))]);
    while let Some(Reverse((_, cost, at))) = open.pop() {
        if at == to {
            let mut path = Vec::new();
            let mut step = at;
            while step != from {
                path.push(step);
                step = came[&step].0;
            }
            path.reverse();
            return Some(path);
        }
        for next in neighbours(at).into_iter().flatten() {
            if !map.walkable(next) {
                continue;
            }
            let cost = cost + 1;
            if came.get(&next).is_some_and(|(_, known)| *known <= cost) {
                continue;
            }
            if came.len() >= MAX_NODES {
                return None;
            }
            came.insert(next, (at, cost));
            open.push(Reverse((cost + distance(next, to), cost, next)));
        }
    }
    None
}

/// Normalized waypoint along the 6-room Foundry floor corridor (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormPoint {
    pub x: f32,
    pub y: f32,
}

pub fn corridor_waypoints(from_idx: usize, to_idx: usize) -> Vec<NormPoint> {
    let room_anchor = |idx: usize| -> (f32, f32, f32) {
        let col = (idx % 3) as f32;
        let cx = (col + 0.5) / 3.0;
        if idx < 3 {
            (cx, 0.22, 0.45)
        } else {
            (cx, 0.78, 0.55)
        }
    };
    let (fx, fy, fdoor_y) = room_anchor(from_idx);
    let (tx, ty, tdoor_y) = room_anchor(to_idx);
    if from_idx == to_idx {
        return vec![NormPoint { x: tx, y: ty }];
    }
    vec![
        NormPoint { x: fx, y: fy },
        NormPoint { x: fx, y: fdoor_y },
        NormPoint { x: fx, y: 0.50 },
        NormPoint { x: tx, y: 0.50 },
        NormPoint { x: tx, y: tdoor_y },
        NormPoint { x: tx, y: ty },
    ]
}

#[cfg(test)]
mod corridor_tests {
    use super::*;

    #[test]
    fn corridor_waypoints_cover_all_room_pairs() {
        for from in 0..6 {
            for to in 0..6 {
                let pts = corridor_waypoints(from, to);
                assert!(!pts.is_empty());
                for p in &pts {
                    assert!((0.0..=1.0).contains(&p.x));
                    assert!((0.0..=1.0).contains(&p.y));
                }
                if from != to {
                    assert!(pts.iter().any(|p| (p.y - 0.50).abs() < f32::EPSILON));
                }
            }
        }
    }
}
