//! Color palettes for the Foundry TUI: foundry, phosphor, ice, and crimson.

use ratatui::style::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeName {
    Foundry,
    Phosphor,
    Ice,
    Crimson,
}

impl ThemeName {
    pub const ALL: [ThemeName; 4] = [
        ThemeName::Foundry,
        ThemeName::Phosphor,
        ThemeName::Ice,
        ThemeName::Crimson,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Foundry => "foundry",
            Self::Phosphor => "phosphor",
            Self::Ice => "ice",
            Self::Crimson => "crimson",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Foundry => "Foundry Amber/Green",
            Self::Phosphor => "Phosphor Green",
            Self::Ice => "Ice Cyan",
            Self::Crimson => "High-Contrast Crimson",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "foundry" => Some(Self::Foundry),
            "phosphor" => Some(Self::Phosphor),
            "ice" => Some(Self::Ice),
            "crimson" => Some(Self::Crimson),
            _ => None,
        }
    }

    pub const fn palette(self) -> Palette {
        match self {
            Self::Foundry => Palette {
                bg_void: Color::Rgb(8, 10, 12),
                bg_panel: Color::Rgb(12, 16, 20),
                bg_header: Color::Rgb(17, 23, 29),
                bg_elevated: Color::Rgb(22, 31, 40),
                border_dim: Color::Rgb(27, 37, 48),
                border_mid: Color::Rgb(40, 55, 70),
                border_bright: Color::Rgb(61, 84, 107),
                amber: Color::Rgb(255, 176, 0),
                emerald: Color::Rgb(51, 255, 102),
                cyan: Color::Rgb(51, 230, 255),
                crimson: Color::Rgb(255, 68, 85),
                magenta: Color::Rgb(213, 102, 255),
                yellow: Color::Rgb(255, 224, 68),
                slate: Color::Rgb(125, 139, 153),
                white: Color::Rgb(230, 237, 243),
            },
            Self::Phosphor => Palette {
                bg_void: Color::Rgb(3, 10, 5),
                bg_panel: Color::Rgb(6, 20, 10),
                bg_header: Color::Rgb(10, 31, 16),
                bg_elevated: Color::Rgb(15, 43, 23),
                border_dim: Color::Rgb(18, 54, 28),
                border_mid: Color::Rgb(29, 82, 44),
                border_bright: Color::Rgb(47, 122, 68),
                amber: Color::Rgb(102, 255, 153),
                emerald: Color::Rgb(51, 255, 102),
                cyan: Color::Rgb(74, 222, 128),
                crimson: Color::Rgb(255, 92, 92),
                magenta: Color::Rgb(134, 239, 172),
                yellow: Color::Rgb(190, 242, 100),
                slate: Color::Rgb(85, 135, 100),
                white: Color::Rgb(220, 252, 231),
            },
            Self::Ice => Palette {
                bg_void: Color::Rgb(5, 9, 18),
                bg_panel: Color::Rgb(9, 17, 33),
                bg_header: Color::Rgb(14, 26, 48),
                bg_elevated: Color::Rgb(20, 36, 66),
                border_dim: Color::Rgb(25, 44, 79),
                border_mid: Color::Rgb(37, 64, 115),
                border_bright: Color::Rgb(57, 98, 173),
                amber: Color::Rgb(56, 189, 248),
                emerald: Color::Rgb(45, 212, 191),
                cyan: Color::Rgb(103, 232, 249),
                crimson: Color::Rgb(251, 113, 133),
                magenta: Color::Rgb(167, 139, 250),
                yellow: Color::Rgb(253, 224, 71),
                slate: Color::Rgb(126, 151, 184),
                white: Color::Rgb(240, 249, 255),
            },
            Self::Crimson => Palette {
                bg_void: Color::Rgb(12, 5, 7),
                bg_panel: Color::Rgb(20, 9, 12),
                bg_header: Color::Rgb(31, 14, 19),
                bg_elevated: Color::Rgb(43, 20, 26),
                border_dim: Color::Rgb(56, 24, 33),
                border_mid: Color::Rgb(84, 35, 48),
                border_bright: Color::Rgb(130, 52, 73),
                amber: Color::Rgb(255, 158, 0),
                emerald: Color::Rgb(74, 222, 128),
                cyan: Color::Rgb(56, 189, 248),
                crimson: Color::Rgb(255, 51, 75),
                magenta: Color::Rgb(244, 114, 182),
                yellow: Color::Rgb(255, 209, 102),
                slate: Color::Rgb(158, 123, 132),
                white: Color::Rgb(255, 241, 242),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg_void: Color,
    pub bg_panel: Color,
    pub bg_header: Color,
    pub bg_elevated: Color,
    pub border_dim: Color,
    pub border_mid: Color,
    pub border_bright: Color,
    pub amber: Color,
    pub emerald: Color,
    pub cyan: Color,
    pub crimson: Color,
    pub magenta: Color,
    pub yellow: Color,
    pub slate: Color,
    pub white: Color,
}

impl Default for Palette {
    fn default() -> Self {
        ThemeName::Foundry.palette()
    }
}

/// `from` moved towards `to` by `share` (`0.0..=1.0`). A colour without RGB values
/// cannot be mixed: `to` is used instead.
pub fn mix(from: Color, to: Color, share: f32) -> Color {
    let (Color::Rgb(r, g, b), Color::Rgb(tr, tg, tb)) = (from, to) else {
        return to;
    };
    let step = |a: u8, z: u8| {
        (f32::from(a) + (f32::from(z) - f32::from(a)) * share.clamp(0.0, 1.0)).round() as u8
    };
    Color::Rgb(step(r, tr), step(g, tg), step(b, tb))
}

pub fn parse_hex_color(raw: &str, fallback: Color) -> Color {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 {
        return fallback;
    }
    let Ok(r) = u8::from_str_radix(&hex[0..2], 16) else {
        return fallback;
    };
    let Ok(g) = u8::from_str_radix(&hex[2..4], 16) else {
        return fallback;
    };
    let Ok(b) = u8::from_str_radix(&hex[4..6], 16) else {
        return fallback;
    };
    Color::Rgb(r, g, b)
}
