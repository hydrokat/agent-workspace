//! The fortress floor: seven walled rooms joined by stone corridors.

use ratatui::layout::Rect;

pub const MIN_WIDTH: u16 = 72;
/// The shortest canvas on which every room holds at least one dwarf.
pub const MIN_HEIGHT: u16 = 20;
const MIN_BOTTOM: u16 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoomId {
    Archives,
    Forges,
    Hall,
    Anvil,
    Staging,
    Pub,
    Quarters,
}

impl RoomId {
    pub const ALL: [RoomId; 7] = [
        RoomId::Archives,
        RoomId::Forges,
        RoomId::Hall,
        RoomId::Anvil,
        RoomId::Staging,
        RoomId::Pub,
        RoomId::Quarters,
    ];

    /// For a room too narrow for its title.
    pub const fn short_title(self) -> &'static str {
        match self {
            RoomId::Archives => "📚 ARCHIVES",
            RoomId::Forges => "⚒ FORGES",
            RoomId::Hall => "👑 HALL",
            RoomId::Anvil => "🧪 ANVIL & CI",
            RoomId::Staging => "🚀 STAGING",
            RoomId::Pub => "🍺 PUB",
            RoomId::Quarters => "💤 QUARTERS",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            RoomId::Archives => "📚 SPEC ARCHIVES",
            RoomId::Forges => "⚒ WORKTREE FORGES",
            RoomId::Hall => "👑 ORCHESTRATOR HALL",
            RoomId::Anvil => "🧪 INTEGRATOR ANVIL & CI",
            RoomId::Staging => "🚀 STAGING DOCK",
            RoomId::Pub => "🍺 COPPER TANKARD PUB",
            RoomId::Quarters => "💤 DWARVEN QUARTERS (0 tokens)",
        }
    }
}

pub type Point = (u16, u16);

/// Coordinates are relative to the top left of the canvas.
#[derive(Debug, Clone)]
pub struct Map {
    pub width: u16,
    pub height: u16,
    rooms: [Rect; 7],
    doors: [Point; 7],
    walkable: Vec<bool>,
    pub torches: [Point; 2],
}

impl Map {
    /// The floor for a canvas of this size, or `None` when it is too small to
    /// draw rooms on.
    pub fn build(width: u16, height: u16) -> Option<Self> {
        if width < MIN_WIDTH || height < MIN_HEIGHT {
            return None;
        }
        let (inner_w, inner_h) = (width - 2, height - 2);
        let bottom_h = (u32::from(inner_h) * 9 / 20) as u16;
        let bottom_h = bottom_h.max(MIN_BOTTOM);
        let upper = inner_h - bottom_h - 2;
        let top_h = upper / 2;
        let mid_h = upper - top_h;
        let left_w = (u32::from(inner_w) * 2 / 5) as u16;
        let right_w = inner_w - left_w - 1;
        let first_row = 1 + top_h;
        let mid_y = first_row + 1;
        let second_row = mid_y + mid_h;
        let bottom_y = second_row + 1;
        let staging_w = inner_w / 4;
        let pub_w = (inner_w - staging_w - 2) / 2;
        let quarters_w = inner_w - staging_w - 2 - pub_w;
        let pub_x = 1 + staging_w + 1;
        let quarters_x = pub_x + pub_w + 1;
        let right_x = 1 + left_w + 1;

        let rooms = [
            Rect::new(1, 1, left_w, top_h),
            Rect::new(right_x, 1, right_w, top_h),
            Rect::new(1, mid_y, left_w, mid_h),
            Rect::new(right_x, mid_y, right_w, mid_h),
            Rect::new(1, bottom_y, staging_w, bottom_h),
            Rect::new(pub_x, bottom_y, pub_w, bottom_h),
            Rect::new(quarters_x, bottom_y, quarters_w, bottom_h),
        ];
        // The upper rooms open downwards and the rest upwards, onto a corridor.
        let doors: [Point; 7] = std::array::from_fn(|i| {
            let room = rooms[i];
            let y = if i < 2 { room.bottom() - 1 } else { room.y };
            (room.x + room.width / 2, y)
        });

        let mut map = Self {
            width,
            height,
            rooms,
            doors,
            walkable: vec![false; usize::from(width) * usize::from(height)],
            torches: [(1 + left_w, first_row), (1 + left_w, second_row)],
        };
        for room in rooms {
            for y in room.y + 1..room.bottom() - 1 {
                for x in room.x + 1..room.right() - 1 {
                    map.open((x, y));
                }
            }
        }
        for x in 1..width - 1 {
            map.open((x, first_row));
            map.open((x, second_row));
        }
        for y in 1..second_row {
            map.open((1 + left_w, y));
        }
        for y in bottom_y..height - 1 {
            map.open((pub_x - 1, y));
            map.open((quarters_x - 1, y));
        }
        for door in doors {
            map.open(door);
        }
        Some(map)
    }

    fn index(&self, (x, y): Point) -> usize {
        usize::from(y) * usize::from(self.width) + usize::from(x)
    }

    fn open(&mut self, point: Point) {
        let index = self.index(point);
        self.walkable[index] = true;
    }

    pub fn walkable(&self, point: Point) -> bool {
        point.0 < self.width && point.1 < self.height && self.walkable[self.index(point)]
    }

    pub fn room(&self, room: RoomId) -> Rect {
        self.rooms[room as usize]
    }

    pub fn door(&self, room: RoomId) -> Point {
        self.doors[room as usize]
    }

    /// The first floor tile inside the door.
    pub fn entrance(&self, room: RoomId) -> Point {
        let (x, y) = self.door(room);
        let inside = if y == self.room(room).y { y + 1 } else { y - 1 };
        (x, inside)
    }

    pub fn room_at(&self, (x, y): Point) -> Option<RoomId> {
        RoomId::ALL
            .into_iter()
            .find(|&room| self.room(room).contains((x, y).into()))
    }
}
