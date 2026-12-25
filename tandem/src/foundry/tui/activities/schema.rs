//! The shape of one `.factory/idle-activities/*.toml` file. It has no field that
//! could name a command, and unknown fields are refused.

use serde::Deserialize;

use crate::foundry::tui::personas::DwarfMood;

pub const MAX_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_SCRIPTS: usize = 128;
const MAX_STEPS: usize = 64;
const MAX_FRAMES: usize = 16;
const MAX_TEXT: usize = 200;
const MAX_SPRITE: usize = 16;
const MAX_ID: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityRoom {
    Quarters,
    Pub,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoodVariants {
    pub proud: Option<String>,
    pub upbeat: Option<String>,
    pub weary: Option<String>,
    pub determined: Option<String>,
    pub relieved: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityStep {
    pub duration_ticks: u32,
    pub frames: Vec<String>,
    pub prop: Option<String>,
    pub bubble: Option<String>,
    #[serde(default)]
    pub mood_variants: MoodVariants,
}

impl ActivityStep {
    /// The bubble written for this mood, if there is one.
    pub fn mood_bubble(&self, mood: DwarfMood) -> Option<&str> {
        let variants = &self.mood_variants;
        match mood {
            DwarfMood::Proud => &variants.proud,
            DwarfMood::Upbeat => &variants.upbeat,
            DwarfMood::Weary => &variants.weary,
            DwarfMood::Determined => &variants.determined,
            DwarfMood::Relieved => &variants.relieved,
        }
        .as_deref()
    }

    fn texts(&self) -> impl Iterator<Item = &str> {
        let variants = &self.mood_variants;
        [
            &self.bubble,
            &variants.proud,
            &variants.upbeat,
            &variants.weary,
            &variants.determined,
            &variants.relieved,
        ]
        .into_iter()
        .filter_map(|text| text.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityScript {
    pub id: String,
    pub name: String,
    pub room: ActivityRoom,
    pub icon: String,
    pub weight: u32,
    pub min_repeat: u32,
    pub max_repeat: u32,
    pub participants: u32,
    pub steps: Vec<ActivityStep>,
}

fn require(ok: bool, what: &str) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| what.to_string())
}

fn within(text: &str, max: usize) -> bool {
    text.chars().count() <= max
}

impl ActivityScript {
    pub fn validate(&self) -> Result<(), String> {
        let id_chars = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        require(
            !self.id.is_empty() && self.id.len() <= MAX_ID && self.id.chars().all(id_chars),
            "id must be lowercase letters, digits and -",
        )?;
        require(within(&self.name, MAX_TEXT), "name is too long")?;
        require(within(&self.icon, MAX_SPRITE), "icon is too long")?;
        require((1..=100).contains(&self.weight), "weight must be 1 to 100")?;
        require(
            self.min_repeat >= 1 && self.min_repeat <= self.max_repeat && self.max_repeat <= 20,
            "repeats must satisfy 1 <= min_repeat <= max_repeat <= 20",
        )?;
        require(
            (1..=2).contains(&self.participants),
            "participants must be 1 or 2",
        )?;
        require(
            (1..=MAX_STEPS).contains(&self.steps.len()),
            "steps must number 1 to 64",
        )?;
        for step in &self.steps {
            require(
                (1..=600).contains(&step.duration_ticks),
                "duration_ticks must be 1 to 600",
            )?;
            require(
                (1..=MAX_FRAMES).contains(&step.frames.len())
                    && step.frames.iter().all(|f| within(f, MAX_SPRITE)),
                "frames must be 1 to 16 short sprites",
            )?;
            require(
                step.prop.as_deref().is_none_or(|p| within(p, MAX_SPRITE)),
                "prop is too long",
            )?;
            require(
                step.texts().all(|text| within(text, MAX_TEXT)),
                "a bubble may be at most 200 characters",
            )?;
        }
        Ok(())
    }
}
