//! The dwarf behind each agent slot: a name, a dwarven role, the technical role
//! under it, and a mood read from how the work has gone.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use crate::foundry::store::models::{AgentSlot, SlotRole, SlotStatus};
use crate::sanitize::clean;

pub const MAX_NAME_CHARS: usize = 32;
/// Narrower than this, a badge drops the family name.
const COMPACT_BELOW: usize = 30;

/// The technical role of each slot a new workspace starts with, by slot index.
pub const DEFAULT_ROLES: [&str; 7] = [
    "orchestrator",
    "backend developer",
    "api engineer",
    "frontend developer",
    "planner",
    "qa engineer",
    "integrator / qa",
];

const NAMES: [&str; 24] = [
    "Balin Copperbrow",
    "Urist Ironbeard",
    "Doren Runecarver",
    "Kili Stonewright",
    "Gimli Hearthstone",
    "Nori Oakenshield",
    "Thrain Gatekeeper",
    "Bram Deepdelver",
    "Ori Flintbeard",
    "Dwalin Anvilhand",
    "Bofur Coalbeard",
    "Bombur Stoutbarrel",
    "Fili Brasshelm",
    "Gloin Emberforge",
    "Oin Silvervein",
    "Bifur Hammerfist",
    "Dori Goldbraid",
    "Fundin Delverstone",
    "Groin Ironfoot",
    "Nain Quartzvein",
    "Telchar Starforge",
    "Mim Shadowdelver",
    "Thror Crownstone",
    "Borin Vaultwarden",
];

pub fn sanitize_dwarf_name(raw: &str) -> Option<String> {
    let cleaned: String = clean(raw)
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .take(MAX_NAME_CHARS)
        .collect();
    let trimmed = cleaned.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub fn allocate_unique_dwarf_name(existing: &HashSet<String>, slot_index: u32) -> String {
    let taken: HashSet<String> = existing.iter().map(|n| n.to_ascii_lowercase()).collect();
    let start = (slot_index as usize) % NAMES.len();
    for offset in 0..NAMES.len() {
        let candidate = NAMES[(start + offset) % NAMES.len()];
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate.to_string();
        }
    }
    let base = NAMES[start];
    for suffix in 2u32.. {
        let candidate = format!("{base} {suffix}");
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate.chars().take(MAX_NAME_CHARS).collect();
        }
    }
    unreachable!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DwarfMood {
    Proud,
    Upbeat,
    Weary,
    Determined,
    Relieved,
}

impl DwarfMood {
    pub const fn as_str(self) -> &'static str {
        match self {
            DwarfMood::Proud => "proud",
            DwarfMood::Upbeat => "upbeat",
            DwarfMood::Weary => "weary",
            DwarfMood::Determined => "determined",
            DwarfMood::Relieved => "relieved",
        }
    }
}

pub fn compute_mood(recent_retries: u32, prs_merged: u32, was_blocked: bool) -> DwarfMood {
    match recent_retries {
        _ if was_blocked => DwarfMood::Relieved,
        0 if prs_merged > 0 => DwarfMood::Proud,
        0 => DwarfMood::Upbeat,
        1 => DwarfMood::Determined,
        _ => DwarfMood::Weary,
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotOverride {
    name: Option<String>,
    role: Option<String>,
}

/// The names and dwarven roles the user chose, from `.factory/personas.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonaOverrides {
    #[serde(default)]
    slots: BTreeMap<String, SlotOverride>,
}

impl PersonaOverrides {
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.message().to_string())
    }
}

/// A user's word on one line, without escapes, at most [`MAX_NAME_CHARS`] long.
fn chosen(text: Option<&String>) -> Option<String> {
    let line: String = clean(text?)
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .take(MAX_NAME_CHARS)
        .collect();
    let line = line.trim().to_string();
    (!line.is_empty()).then_some(line)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DwarfPersona {
    pub dwarf_name: String,
    pub dwarf_role: String,
    pub tech_role: String,
}

fn dwarf_role(tech_role: &str) -> &'static str {
    match tech_role {
        "orchestrator" => "High Thane",
        "planner" => "Guild Chronicler",
        "backend developer" => "Forge Master",
        "frontend developer" => "Stonewright",
        "api engineer" => "Runesmith",
        "qa engineer" => "Tunnel Scout",
        "integrator / qa" => "Gate Warden",
        _ => "Journeyman",
    }
}

/// The roster name for a slot; past its end the names repeat with a number.
fn roster_name(slot_index: u32) -> String {
    let index = slot_index as usize;
    let name = NAMES[index % NAMES.len()];
    match index / NAMES.len() {
        0 => name.to_string(),
        round => format!("{name} {}", round + 1),
    }
}

pub fn assign_persona(
    slot_index: u32,
    tech_role: &str,
    overrides: &PersonaOverrides,
) -> DwarfPersona {
    let user = overrides.slots.get(&slot_index.to_string());
    DwarfPersona {
        dwarf_name: chosen(user.and_then(|o| o.name.as_ref()))
            .unwrap_or_else(|| roster_name(slot_index)),
        dwarf_role: chosen(user.and_then(|o| o.role.as_ref()))
            .unwrap_or_else(|| dwarf_role(tech_role).to_string()),
        tech_role: tech_role.to_string(),
    }
}

impl DwarfPersona {
    /// The slot as a new workspace stores it: the orchestrator at work, the rest
    /// idle in the pub.
    pub fn new_slot(&self, slot_index: u32) -> AgentSlot {
        let (status, room) = if self.tech_role == "orchestrator" {
            (SlotStatus::Working, "hall")
        } else {
            (SlotStatus::IdlePub, "pub")
        };
        AgentSlot {
            id: format!("slot-{slot_index}"),
            slot_index,
            dwarf_name: self.dwarf_name.clone(),
            dwarf_role: self.dwarf_role.clone(),
            tech_role: self.tech_role.clone(),
            role: SlotRole::for_tech_role(&self.tech_role),
            status,
            current_task: None,
            pid: None,
            heartbeat_at: None,
            room: room.to_string(),
            pos_x: 0,
            pos_y: 0,
            activity: String::new(),
            mood: DwarfMood::Upbeat.as_str().to_string(),
            last_task: None,
            prs_merged: 0,
            repo_id: None,
            cli: None,
            model: None,
            tools: Vec::new(),
            bubble: None,
            convo_log: Vec::new(),
        }
    }
}

fn short_tech_role(tech_role: &str) -> String {
    tech_role
        .replace("developer", "dev")
        .replace("engineer", "eng")
}

/// The two lines that label a dwarf in `width` columns: name and dwarven role,
/// then the technical role below.
pub fn badge_lines(persona: &DwarfPersona, width: usize) -> [String; 2] {
    let full = format!("{} · {}", persona.dwarf_name, persona.dwarf_role);
    if width >= COMPACT_BELOW && full.width() <= width {
        return [full, format!("└ {}", persona.tech_role)];
    }
    let first = persona
        .dwarf_name
        .split_whitespace()
        .next()
        .unwrap_or_default();
    [
        format!("{first} · {}", persona.dwarf_role),
        format!("└ {}", short_tech_role(&persona.tech_role)),
    ]
}

#[cfg(test)]
mod naming_tests {
    use super::*;

    #[test]
    fn allocates_unique_dwarven_names_beyond_base_pool() {
        let mut taken = HashSet::new();
        for idx in 1..=30u32 {
            let name = allocate_unique_dwarf_name(&taken, idx);
            assert!(name.len() <= MAX_NAME_CHARS);
            assert!(taken.insert(name.to_ascii_lowercase()), "duplicate: {name}");
        }
    }

    #[test]
    fn sanitize_dwarf_name_strips_ansi_and_caps_length() {
        let dirty = "\x1b[31mUrist\x1b[0m\n\tIronbeard-of-the-Deepest-Mountain-Hall";
        let clean_name = sanitize_dwarf_name(dirty).unwrap();
        assert!(!clean_name.contains('\x1b'));
        assert!(!clean_name.contains('\n'));
        assert!(clean_name.chars().count() <= MAX_NAME_CHARS);
        assert_eq!(sanitize_dwarf_name("   \x1b[31m\x1b[0m  "), None);
    }
}
