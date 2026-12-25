//! What idle and dismissed dwarves do, read from TOML files. Playing one costs no
//! tokens: nothing in a script is run, and only a fixed set of tokens is replaced.

pub mod schema;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use self::schema::{ActivityRoom, ActivityScript, MAX_FILE_BYTES, MAX_SCRIPTS};
use super::personas::DwarfMood;
use crate::sanitize::clean;

macro_rules! starter {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!(
                "../../../../../templates/foundry/idle-activities/",
                $name
            )),
        )
    };
}

const STARTERS: [(&str, &str); 13] = [
    starter!("README.md"),
    starter!("brewing-tea.toml"),
    starter!("polishing-gear.toml"),
    starter!("practicing-instrument.toml"),
    starter!("pub-dice-and-stories.toml"),
    starter!("pub-socializing.toml"),
    starter!("reading-lore.toml"),
    starter!("sleeping.toml"),
    starter!("snacking.toml"),
    starter!("stargazing-balcony.toml"),
    starter!("tending-plants.toml"),
    starter!("woodcarving.toml"),
    starter!("working-out.toml"),
];

/// The shipped files, as `(name, contents)`.
pub fn starters() -> &'static [(&'static str, &'static str)] {
    &STARTERS
}

/// Writes the shipped files that are not there yet. Anything already at a path,
/// a symlink included, is left alone.
pub fn seed(dir: &Path) -> std::io::Result<()> {
    for (name, text) in STARTERS {
        let created = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(name));
        match created {
            Ok(mut file) => file.write_all(text.as_bytes())?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The values a bubble's tokens stand for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub dwarf_name: String,
    pub other_dwarf: String,
    pub dwarf_role: String,
    pub tech_role: String,
    pub last_task: String,
    pub retry_count: u32,
    pub prs_merged: u32,
    pub mood: DwarfMood,
}

impl Tokens {
    fn value(&self, name: &str) -> Option<String> {
        Some(match name {
            "dwarf_name" => self.dwarf_name.clone(),
            "other_dwarf" => self.other_dwarf.clone(),
            "dwarf_role" => self.dwarf_role.clone(),
            "tech_role" => self.tech_role.clone(),
            "last_task" => self.last_task.clone(),
            "retry_count" => self.retry_count.to_string(),
            "prs_merged" => self.prs_merged.to_string(),
            "mood" => self.mood.as_str().to_string(),
            _ => return None,
        })
    }
}

/// Replaces the known `{token}`s in one pass, so a value is never expanded again,
/// and returns one line without escapes.
pub fn hydrate(template: &str, tokens: &Tokens) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let known = after
            .find('}')
            .and_then(|close| Some((close, tokens.value(&after[..close])?)));
        match known {
            Some((close, value)) => {
                out.push_str(&value);
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    clean(&out).replace(['\n', '\t'], " ")
}

/// The activities that loaded, and why the other files did not.
#[derive(Debug, Clone, Default)]
pub struct Library {
    scripts: Vec<Arc<ActivityScript>>,
    warnings: Vec<String>,
}

fn toml_files(dir: &Path) -> Vec<(String, fs::Metadata)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(String, fs::Metadata)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            name.ends_with(".toml").then_some((name, metadata))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn read_script(path: &Path, metadata: &fs::Metadata) -> Result<ActivityScript, String> {
    if !metadata.is_file() {
        return Err("it is not a regular file".to_string());
    }
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text))
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err("it is over 64 KiB".to_string());
    }
    let script: ActivityScript =
        toml::from_str(&text).map_err(|e| clean(e.message()).replace('\n', " "))?;
    script.validate()?;
    Ok(script)
}

impl Library {
    /// Reads every `*.toml` file in `dir`, in name order. Never follows a symlink.
    pub fn load(dir: &Path) -> Self {
        let mut library = Self::default();
        if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
            library
                .warnings
                .push("The activities folder is a symlink, so nothing was loaded.".to_string());
            return library;
        }
        for (name, metadata) in toml_files(dir) {
            let shown = clean(&name);
            if library.scripts.len() >= MAX_SCRIPTS {
                library.warnings.push(format!(
                    "Only the first {MAX_SCRIPTS} activities were loaded; {shown} and later were not."
                ));
                break;
            }
            match read_script(&dir.join(&name), &metadata) {
                Ok(script) if library.scripts.iter().any(|s| s.id == script.id) => {
                    library
                        .warnings
                        .push(format!("{shown} was skipped: id {} is taken.", script.id));
                }
                Ok(script) => library.scripts.push(Arc::new(script)),
                Err(error) => library
                    .warnings
                    .push(format!("{shown} was skipped: {error}")),
            }
        }
        library
    }

    /// Changes whenever a script file is added, removed or edited.
    pub fn signature(dir: &Path) -> Vec<(String, u64, Option<std::time::SystemTime>)> {
        toml_files(dir)
            .into_iter()
            .map(|(name, metadata)| (name, metadata.len(), metadata.modified().ok()))
            .collect()
    }

    pub fn scripts(&self) -> &[Arc<ActivityScript>] {
        &self.scripts
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// A script for `room` that `dwarves` can play, chosen by weight from `draw`.
    pub fn pick(
        &self,
        room: ActivityRoom,
        dwarves: u32,
        draw: u64,
    ) -> Option<&Arc<ActivityScript>> {
        let fitting: Vec<&Arc<ActivityScript>> = self
            .scripts
            .iter()
            .filter(|s| s.room == room && s.participants <= dwarves)
            .collect();
        let total: u64 = fitting.iter().map(|s| u64::from(s.weight)).sum();
        let mut left = draw.checked_rem(total)?;
        fitting.into_iter().find(|script| {
            let weight = u64::from(script.weight);
            let chosen = left < weight;
            left = left.saturating_sub(weight);
            chosen
        })
    }
}

/// One dwarf, or two, part way through a script.
#[derive(Debug, Clone)]
pub struct Performance {
    script: Arc<ActivityScript>,
    step: usize,
    ticks: u32,
    plays_left: u32,
}

impl Performance {
    pub fn new(script: Arc<ActivityScript>, draw: u64) -> Self {
        let span = u64::from(script.max_repeat - script.min_repeat) + 1;
        let plays_left = script.min_repeat + (draw % span) as u32;
        Self {
            script,
            step: 0,
            ticks: 0,
            plays_left,
        }
    }

    pub fn script(&self) -> &ActivityScript {
        &self.script
    }

    /// Which of the participants acts in this step: they take turns.
    pub fn speaker(&self) -> usize {
        self.step % self.script.participants as usize
    }

    pub fn current(&self) -> &schema::ActivityStep {
        &self.script.steps[self.step]
    }

    pub fn frame(&self) -> &str {
        let frames = &self.current().frames;
        // Four ticks a frame, or one when the step is too short to show them all.
        let pace = if self.current().duration_ticks >= 4 * frames.len() as u32 {
            4
        } else {
            1
        };
        &frames[(self.ticks / pace) as usize % frames.len()]
    }

    /// Advances one tick; true when the last play has ended.
    pub fn tick(&mut self) -> bool {
        self.ticks += 1;
        if self.ticks < self.current().duration_ticks {
            return false;
        }
        self.ticks = 0;
        self.step += 1;
        if self.step < self.script.steps.len() {
            return false;
        }
        self.plays_left = self.plays_left.saturating_sub(1);
        self.step = 0;
        self.plays_left == 0
    }
}
