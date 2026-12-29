//! Draws the cave fortress: rock, caverns and their furniture, tunnels, the gate
//! and the surface. Agents and room text are drawn on top by `floor6`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::cave::{CaveMap, ROOMS, Tile, scatter};
use crate::foundry::tui::theme::{Palette, mix};

const GATE_LABEL: &str = "═[ SURFACE GATE ]═";
const CORRIDOR_LABEL: &str = "═[ X-REPO SYNC CORRIDOR ]═";
/// Ticks between two looks of the lava and the torches.
const FLICKER: u64 = 3;

pub struct Terrain<'a> {
    pub map: &'a CaveMap,
    pub palette: &'a Palette,
    /// One accent colour per room.
    pub accents: [Color; ROOMS],
    pub ascii: bool,
    /// Stands still when motion is reduced or the Foundry is paused.
    pub tick: u64,
    pub packets: bool,
}

struct Look {
    glyph: char,
    fg: Color,
    bg: Color,
    bold: bool,
}

impl Look {
    fn new(glyph: char, fg: Color, bg: Color) -> Self {
        Self {
            glyph,
            fg,
            bg,
            bold: false,
        }
    }
}

/// What stands in each room, and its ASCII form.
const FURNITURE: [[(char, char); 5]; ROOMS] = [
    [('╬', '#'), ('≈', '~'), ('╥', 'T'), ('╬', '#'), ('¤', 'o')],
    [('┬', 'T'), ('╤', 'T'), ('/', '/'), ('≡', '='), ('¤', 'o')],
    [('≡', '='), ('║', '|'), ('≡', '='), ('■', 'm'), ('┬', 'T')],
    [('┬', 'T'), ('■', 'm'), ('○', 'o'), ('┬', 'T'), ('■', 'm')],
    [('□', 'n'), ('■', 'm'), ('□', 'n'), ('≡', '='), ('/', '/')],
    [('†', '+'), ('╪', '#'), ('†', '+'), ('┼', '+'), ('†', '+')],
];

impl Terrain<'_> {
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        for y in 0..area.height {
            for x in 0..area.width {
                let look = self.look(x, y);
                let mut style = Style::default().fg(look.fg).bg(look.bg);
                if look.bold {
                    style = style.add_modifier(Modifier::BOLD);
                }
                buf[(area.x + x, area.y + y)]
                    .set_char(look.glyph)
                    .set_style(style);
            }
        }
        if self.packets {
            self.render_packets(area, buf);
        }
        self.render_signs(area, buf);
    }

    fn pick(&self, fancy: char, ascii: char) -> char {
        if self.ascii { ascii } else { fancy }
    }

    fn look(&self, x: u16, y: u16) -> Look {
        let p = self.palette;
        let void = p.bg_void;
        let roll = scatter(x, y, 90) % 100;
        match self.map.tile((x, y)) {
            Tile::Rock => self.rock(x, y, roll),
            Tile::Grass => {
                let soil = mix(void, p.emerald, 0.07);
                let glyph = match roll {
                    0..=17 => ',',
                    18..=31 => '.',
                    32..=39 => '"',
                    40..=43 => '\'',
                    _ => ' ',
                };
                Look::new(glyph, mix(void, p.emerald, 0.34), soil)
            }
            Tile::Tree => {
                let (fancy, plain) = if roll < 70 {
                    ('♠', '^')
                } else {
                    ('♣', '&')
                };
                Look::new(
                    self.pick(fancy, plain),
                    mix(void, p.emerald, 0.45),
                    mix(void, p.emerald, 0.07),
                )
            }
            Tile::Trail => {
                let glyph = if roll < 60 { '░' } else { ' ' };
                Look::new(
                    self.pick(glyph, if roll < 40 { '.' } else { ' ' }),
                    mix(void, p.amber, 0.30),
                    mix(void, p.amber, 0.07),
                )
            }
            Tile::Ridge => Look::new(
                self.pick(if roll < 55 { '▒' } else { '▓' }, '%'),
                mix(void, p.slate, 0.75),
                mix(void, p.slate, 0.35),
            ),
            Tile::Tower => self.tower(x, y),
            Tile::Tunnel => Look::new(
                if roll < 22 { self.pick('·', '.') } else { ' ' },
                mix(void, p.slate, 0.55),
                void,
            ),
            Tile::Rail => Look::new(self.rail(x, y), mix(void, p.slate, 0.80), void),
            Tile::Wall(room) => Look::new('#', self.accents[usize::from(room)], void),
            Tile::Floor(room) | Tile::Panel(room) => Look::new(
                self.pick('·', '.'),
                mix(void, self.accents[usize::from(room)], 0.55),
                void,
            ),
            Tile::Prop(room) => self.prop(x, y, usize::from(room)),
            Tile::Lava => {
                let hot = scatter(x, y, (self.tick / FLICKER) as u32).is_multiple_of(5);
                Look::new(
                    self.pick('≈', '~'),
                    mix(p.crimson, p.amber, if hot { 0.95 } else { 0.60 }),
                    mix(void, p.crimson, 0.50),
                )
            }
        }
    }

    fn rock(&self, x: u16, y: u16, roll: u32) -> Look {
        let p = self.palette;
        let block = scatter(x / 2, y, 91) % 3;
        let bg = mix(p.bg_void, p.slate, [0.10, 0.16, 0.22][block as usize]);
        let fg = mix(p.bg_void, p.slate, 0.36);
        let glyph = match roll {
            0 => self.pick('♦', '*'),
            1 => '+',
            2..=45 => self.pick('▒', ':'),
            46..=75 => self.pick('░', '.'),
            _ => ' ',
        };
        let gem = roll <= 1;
        Look::new(glyph, if gem { p.slate } else { fg }, bg)
    }

    fn tower(&self, x: u16, y: u16) -> Look {
        let p = self.palette;
        let (gx, gy) = self.map.gate;
        let stone = mix(p.bg_void, p.slate, 0.45);
        if x.abs_diff(gx) == 2 && y + 1 == gy {
            let lit = (self.tick / FLICKER + u64::from(x)).is_multiple_of(3);
            let flame = if lit { p.yellow } else { p.amber };
            let mut torch = Look::new(self.pick('♦', '*'), flame, stone);
            torch.bold = true;
            return torch;
        }
        let glyph = if y + 1 == gy {
            self.pick('╬', '#')
        } else {
            self.pick('▓', '#')
        };
        Look::new(glyph, mix(p.bg_void, p.slate, 0.90), stone)
    }

    /// A rail follows the tunnel tiles it borders.
    fn rail(&self, x: u16, y: u16) -> char {
        let open = |dx: i32, dy: i32| {
            let (x, y) = (i32::from(x) + dx, i32::from(y) + dy);
            x >= 0 && y >= 0 && self.map.tile((x as u16, y as u16)) == Tile::Tunnel
        };
        let (up, down) = (open(0, -1), open(0, 1));
        let (left, right) = (open(-1, 0), open(1, 0));
        if self.ascii {
            return match (up || down, left || right) {
                (true, true) | (false, false) => '+',
                (true, false) => '=',
                (false, true) => '|',
            };
        }
        match (up, down, left, right) {
            (true, _, false, false) | (false, true, false, false) => '═',
            (false, false, _, _) if left || right => '║',
            (true, false, true, false) => '╝',
            (true, false, false, true) => '╚',
            (false, true, true, false) => '╗',
            (false, true, false, true) => '╔',
            (false, false, false, false) => {
                if open(1, 1) {
                    '╔'
                } else if open(-1, 1) {
                    '╗'
                } else if open(1, -1) {
                    '╚'
                } else {
                    '╝'
                }
            }
            _ => '╬',
        }
    }

    fn prop(&self, x: u16, y: u16, room: usize) -> Look {
        let p = self.palette;
        let accent = self.accents[room];
        let kind = (scatter(x / 2, y, 92) % 5) as usize;
        let (fancy, plain) = FURNITURE[room][kind];
        let glyph = self.pick(fancy, plain);
        if room == 0 && kind < 2 {
            return Look::new(glyph, p.amber, mix(p.bg_void, p.crimson, 0.55));
        }
        if room == 4 && kind == 1 && scatter(x / 4, y, 93).is_multiple_of(3) {
            let water = mix(p.bg_void, p.cyan, 0.30);
            return Look::new(self.pick('≈', '~'), p.cyan, water);
        }
        Look::new(glyph, accent, p.bg_void)
    }

    /// Work passing through the main tunnel.
    fn render_packets(&self, area: Rect, buf: &mut Buffer) {
        let p = self.palette;
        let track = &self.map.track;
        let span = track.len() as u64;
        if span == 0 {
            return;
        }
        for (color, offset, eastward) in [
            (p.cyan, 0, true),
            (p.magenta, 17, true),
            (p.emerald, 9, false),
            (p.amber, 29, false),
        ] {
            let at = ((self.tick + offset) % span) as usize;
            let (x, y) = track[if eastward { at } else { track.len() - 1 - at }];
            if x < area.width && y < area.height {
                buf[(area.x + x, area.y + y)]
                    .set_char(self.pick('♦', '*'))
                    .set_style(Style::default().bg(p.bg_void).fg(color));
            }
        }
    }

    fn render_signs(&self, area: Rect, buf: &mut Buffer) {
        let p = self.palette;
        let sign = Style::default()
            .bg(p.bg_void)
            .fg(p.white)
            .add_modifier(Modifier::BOLD);
        let (gx, gy) = self.map.gate;
        self.put(area, buf, gx, gy, GATE_LABEL, sign);
        let (cx, cy) = self.map.corridor;
        self.put(area, buf, cx, cy, CORRIDOR_LABEL, sign);
        let (left, right) = if self.ascii {
            ("^", "^")
        } else {
            ("♣", "♠")
        };
        let title = format!(" {left} SURFACE · OUTSIDE {right} ");
        let style = Style::default()
            .bg(mix(p.bg_void, p.emerald, 0.07))
            .fg(mix(p.bg_void, p.emerald, 0.70));
        self.put(area, buf, gx / 2, 0, &title, style);
    }

    /// Writes `text` centred on column `x` of the map.
    fn put(&self, area: Rect, buf: &mut Buffer, x: u16, y: u16, text: &str, style: Style) {
        let text = if self.ascii {
            text.replace('═', "=").replace('·', "-")
        } else {
            text.to_string()
        };
        let spot = centred(area, x, y, &text);
        if y < area.height {
            buf.set_stringn(
                area.x + spot.x,
                area.y + spot.y,
                text,
                usize::from(spot.width),
                style,
            );
        }
    }
}

/// Where `text` goes, on the map, when it is centred on column `x`.
fn centred(area: Rect, x: u16, y: u16, text: &str) -> Rect {
    let width = (text.chars().count() as u16).min(area.width);
    let start = x.saturating_sub(width / 2).min(area.width - width);
    Rect::new(start, y, width, 1)
}

/// The parts of the map that hold the names of the gate and the main tunnel.
pub(super) fn signs(map: &CaveMap, area: Rect) -> [Rect; 2] {
    [(map.gate, GATE_LABEL), (map.corridor, CORRIDOR_LABEL)]
        .map(|((x, y), text)| centred(area, x, y, text))
}
