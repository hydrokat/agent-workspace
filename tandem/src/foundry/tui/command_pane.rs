//! Always-visible Foundry command pane rendered below Agent Logs, reusing
//! `chat_pane::parse_command` and dispatching asynchronously through `Executor`.

use std::collections::VecDeque;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::chat_pane::{SlashCommand, parse_command};
use super::theme::Palette;
use crate::factory::redact::{RedactContext, redact};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_COMMAND_PANE: usize = 10_200;
pub const MAX_CMD_CHARS: usize = 2_000;
pub const MAX_CMD_HISTORY: usize = 50;

pub const COMMAND_HELP: [&str; 11] = [
    "/idea <text> | /retry <I#n> | /choose [I#n] <option number>",
    "/plan [spec] | /revise <note> | /reject",
    "/build [sprint] | /hotfix <what> | /abort | /cancel-sprint",
    "/merge <#pr|!mr> (readiness check) | /force-merge <#pr|!mr> (confirm in PRS tab)",
    "/status | /prs | /activity | /settings",
    "/logs <slot|@A1> | /inspect <slot> | /wake <dwarf> | /dismiss <dwarf>",
    "/help — show this command list",
    "Focus: click here or press / · Tab cycles panes · Esc blurs",
    "History: Up/Down recalls up to 50 redacted commands",
    "Tmux switch: Ctrl+g always passes through",
    "Security: /force-merge never merges without explicit user confirmation",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSubmit {
    Empty,
    Help,
    Parsed { raw: String, command: SlashCommand },
    Error { raw: String, message: String },
}

#[derive(Debug, Clone, Default)]
pub struct CommandPane {
    input: String,
    history: VecDeque<String>,
    history_index: Option<usize>,
    draft: String,
    in_flight: usize,
    pub status: Option<String>,
}

impl CommandPane {
    pub fn is_running(&self) -> bool {
        self.in_flight > 0
    }

    pub fn begin_command(&mut self) {
        self.in_flight = self.in_flight.saturating_add(1);
    }

    pub fn end_command(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }
    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn history(&self) -> &VecDeque<String> {
        &self.history
    }

    pub fn push_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        if self.input.chars().count() < MAX_CMD_CHARS {
            self.input.push(ch);
            self.history_index = None;
        }
    }

    pub fn seed(&mut self, ch: char) {
        if self.input.is_empty() {
            self.push_char(ch);
        }
    }

    pub fn pop_char(&mut self) {
        self.input.pop();
        self.history_index = None;
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.history_index = None;
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_index {
            None => {
                self.draft = self.input.clone();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(idx) => idx - 1,
        };
        self.history_index = Some(next);
        self.input = self.history[next].clone();
    }

    pub fn history_next(&mut self) {
        let Some(idx) = self.history_index else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_index = None;
            self.input = std::mem::take(&mut self.draft);
        } else {
            let next = idx + 1;
            self.history_index = Some(next);
            self.input = self.history[next].clone();
        }
    }

    pub fn submit(&mut self, redaction: &RedactContext) -> CommandSubmit {
        let cleaned = clean(&self.input);
        let trimmed: String = cleaned.trim().chars().take(MAX_CMD_CHARS).collect();
        self.clear_input();
        self.draft.clear();
        if trimmed.is_empty() {
            return CommandSubmit::Empty;
        }
        let redacted = redact(&trimmed, redaction).into_string();
        if self.history.back().map(String::as_str) != Some(redacted.as_str()) {
            self.history.push_back(redacted.clone());
            while self.history.len() > MAX_CMD_HISTORY {
                self.history.pop_front();
            }
        }
        if trimmed == "/help" {
            self.status = Some("Listed commands in Logs.".to_string());
            return CommandSubmit::Help;
        }
        match parse_command(&trimmed) {
            Ok(command) => {
                self.status = None;
                CommandSubmit::Parsed {
                    raw: trimmed,
                    command,
                }
            }
            Err(message) => {
                let safe_msg = redact(&clean(&message), redaction).into_string();
                self.status = Some(safe_msg.clone());
                CommandSubmit::Error {
                    raw: redacted,
                    message: safe_msg,
                }
            }
        }
    }
}

pub fn render_command_pane(
    area: Rect,
    buf: &mut Buffer,
    pane: &CommandPane,
    focused: bool,
    palette: &Palette,
    hits: &mut HitMap,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let bg = Style::default().bg(palette.bg_panel).fg(palette.white);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].set_symbol(" ").set_style(bg);
        }
    }
    hits.push(area, Hit::Row(HIT_COMMAND_PANE));

    let hdr_bg = Style::default()
        .bg(palette.bg_header)
        .fg(if focused { palette.cyan } else { palette.amber })
        .add_modifier(Modifier::BOLD);
    for x in area.x..area.right() {
        buf[(x, area.y)].set_symbol(" ").set_style(hdr_bg);
    }
    let hint = if pane.is_running() {
        "COMMAND  [running…]"
    } else if focused {
        "COMMAND  [/help  ↑↓ history  Enter run  Esc blur]"
    } else {
        "COMMAND  [click or / to focus · /help]"
    };
    buf.set_stringn(
        area.x + 1,
        area.y,
        hint,
        usize::from(area.width.saturating_sub(2)),
        hdr_bg,
    );

    if area.height < 2 {
        return;
    }
    let ascii = std::env::var("TANDEM_ASCII").is_ok_and(|v| v == "1");
    let cursor = if ascii { "_" } else { "█" };
    let input_y = area.y + 1;
    let available = usize::from(area.width.saturating_sub(4)).max(1);
    let sanitized = clean(&pane.input);
    let (display, fg) = if focused || !sanitized.is_empty() {
        let chars: Vec<char> = sanitized.chars().collect();
        let start = chars.len().saturating_sub(available.saturating_sub(1));
        let tail: String = chars[start..].iter().collect();
        let line = if focused {
            format!("> {tail}{cursor}")
        } else {
            format!("> {tail}")
        };
        (line, palette.white)
    } else {
        (
            "> Press / to run a command (/help)".to_string(),
            palette.slate,
        )
    };
    buf.set_stringn(
        area.x + 1,
        input_y,
        &display,
        usize::from(area.width.saturating_sub(2)),
        Style::default().bg(palette.bg_panel).fg(fg),
    );

    if area.height >= 3 {
        let sep_y = area.y + 2;
        if let Some(status) = pane.status.as_deref() {
            buf.set_stringn(
                area.x + 1,
                sep_y,
                clean(status),
                usize::from(area.width.saturating_sub(2)),
                Style::default().bg(palette.bg_panel).fg(palette.amber),
            );
        } else {
            let line = if ascii { "-" } else { "─" };
            let style = Style::default().bg(palette.bg_panel).fg(palette.border_mid);
            for x in area.x..area.right() {
                buf[(x, sep_y)].set_symbol(line).set_style(style);
            }
        }
    }
}
