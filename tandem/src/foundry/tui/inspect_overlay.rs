//! `/inspect <slot>`: the end of a worker's log, redacted, over the dashboard.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::chat_pane::{slot_number, wrap};
use super::fortress::render::plain_line;
use crate::factory::redact::{RedactContext, redact};
use crate::sanitize::clean;

const TAIL_BYTES: u64 = 128 * 1024;
const MAX_LINES: usize = 500;
const MAX_LINE_CHARS: usize = 2000;
/// Animation steps between two reads while following: about a second.
const REFRESH_TICKS: u32 = 12;

#[derive(Debug)]
pub enum InspectError {
    Slot,
    Outside,
    Io(std::io::Error),
}

impl std::fmt::Display for InspectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Slot => write!(f, "A slot is a number, such as 1 or @A1."),
            Self::Outside => write!(
                f,
                "That log is not a file in .factory/logs, so it is not shown."
            ),
            Self::Io(e) => write!(f, "The log could not be read: {e}"),
        }
    }
}

impl From<std::io::Error> for InspectError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub fn parse_slot(text: &str) -> Result<u32, InspectError> {
    slot_number(text).ok_or(InspectError::Slot)
}

/// One log entry as shown: no escapes first, so a split secret is whole again
/// when it is redacted.
fn shown(raw: &str, redaction: &RedactContext) -> Vec<String> {
    let entry = serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| {
            let text = value.get("line").or_else(|| value.get("text"))?;
            text.as_str().map(str::to_string)
        });
    let text = clean(entry.as_deref().unwrap_or(raw));
    redact(&text, redaction)
        .into_string()
        .lines()
        .map(|line| plain_line(&line.chars().take(MAX_LINE_CHARS).collect::<String>()))
        .collect()
}

/// The end of `path`, which must be a regular file directly in `logs`, and
/// whether its start was left out.
pub fn read_end(logs: &Path, path: &Path) -> Result<(String, bool), InspectError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(InspectError::Outside);
    }
    let real = path.canonicalize()?;
    if real.parent() != Some(logs.canonicalize()?.as_path()) {
        return Err(InspectError::Outside);
    }
    let mut file = fs::File::open(real)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), start > 0))
}

/// The last lines of the log at `path`, redacted, as `/logs` shows them.
pub fn read_tail(logs: &Path, path: &Path) -> Result<Vec<String>, InspectError> {
    let (text, cut_off) = read_end(logs, path)?;
    let redaction = RedactContext::from_env();
    // A cut-off first line could be half of a secret, so it is dropped.
    let mut lines: Vec<String> = text
        .lines()
        .skip(usize::from(cut_off))
        .flat_map(|raw| shown(raw, &redaction))
        .collect();
    let cut = lines.len().saturating_sub(MAX_LINES);
    lines.drain(..cut);
    if cut > 0 || cut_off {
        lines.insert(0, "… earlier lines are not shown".to_string());
    }
    Ok(lines)
}

pub struct InspectOverlay {
    slot: u32,
    name: String,
    lines: Option<Vec<String>>,
    /// Rows scrolled up from the end; zero follows the tail.
    back: usize,
    page: usize,
    ticks: u32,
}

impl InspectOverlay {
    pub fn new(slot: u32, name: &str) -> Self {
        Self {
            slot,
            name: plain_line(name),
            lines: None,
            back: 0,
            page: 10,
            ticks: 0,
        }
    }

    pub fn slot(&self) -> u32 {
        self.slot
    }

    pub fn set_lines(&mut self, lines: Vec<String>) {
        self.lines = Some(lines);
    }

    /// True when it is time to read the log again.
    pub fn tick(&mut self) -> bool {
        if self.back > 0 {
            return false;
        }
        self.ticks = (self.ticks + 1) % REFRESH_TICKS;
        self.ticks == 0
    }

    pub fn scroll(&mut self, rows: isize) {
        self.back = self.back.saturating_add_signed(rows);
    }

    pub fn handle_key(&mut self, code: KeyCode) {
        let page = self.page as isize;
        match code {
            KeyCode::Up => self.scroll(1),
            KeyCode::Down => self.scroll(-1),
            KeyCode::PageUp => self.scroll(page),
            KeyCode::PageDown => self.scroll(-page),
            KeyCode::Home => self.back = usize::MAX,
            KeyCode::End => self.back = 0,
            _ => {}
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let outer = Rect::new(
            area.x + area.width / 20,
            area.y + area.height / 20,
            area.width - area.width / 10,
            area.height - area.height / 10,
        );
        Clear.render(outer, buf);
        let following = if self.back == 0 {
            "following"
        } else {
            "End follows"
        };
        let block = Block::default().borders(Borders::ALL).title(format!(
            " LOG — slot {} {} [{following}] · Esc closes ",
            self.slot, self.name
        ));
        let inner = block.inner(outer);
        block.render(outer, buf);
        let width = usize::from(inner.width);
        let height = usize::from(inner.height);
        self.page = height.max(1);
        let rows: Vec<String> = match &self.lines {
            None => vec!["Reading the log…".to_string()],
            Some(lines) if lines.is_empty() => vec!["The log is empty.".to_string()],
            Some(lines) => lines.iter().flat_map(|line| wrap(line, width)).collect(),
        };
        let furthest = rows.len().saturating_sub(height);
        self.back = self.back.min(furthest);
        for (offset, row) in rows
            .iter()
            .skip(furthest - self.back)
            .take(height)
            .enumerate()
        {
            buf.set_stringn(
                inner.x,
                inner.y + offset as u16,
                row,
                width,
                ratatui::style::Style::default(),
            );
        }
    }
}
