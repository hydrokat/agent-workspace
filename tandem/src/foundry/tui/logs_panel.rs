//! Real-time agent logs panel: bounded ring buffer, severity filters, repo scoping, auto-scroll.

use std::collections::VecDeque;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::chat_pane::wrap;
use super::theme::Palette;
use crate::factory::redact::{RedactContext, redact};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const MAX_LOG_ENTRIES: usize = 500;
/// With less room than this beside its labels, a message starts under them.
const MIN_MESSAGE_WIDTH: usize = 20;
const NARROW_INDENT: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Handoff,
    Query,
    Warn,
    Error,
}

impl LogLevel {
    pub const FILTERS: [Option<LogLevel>; 6] = [
        None,
        Some(LogLevel::Info),
        Some(LogLevel::Handoff),
        Some(LogLevel::Query),
        Some(LogLevel::Warn),
        Some(LogLevel::Error),
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Handoff => "HANDOFF",
            Self::Query => "QUERY",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "INFO" => Some(Self::Info),
            "HANDOFF" => Some(Self::Handoff),
            "QUERY" => Some(Self::Query),
            "WARN" | "WARNING" => Some(Self::Warn),
            "ERROR" | "ERR" => Some(Self::Error),
            _ => None,
        }
    }

    pub const fn filter_index(filter: Option<LogLevel>) -> usize {
        match filter {
            None => 0,
            Some(Self::Info) => 1,
            Some(Self::Handoff) => 2,
            Some(Self::Query) => 3,
            Some(Self::Warn) => 4,
            Some(Self::Error) => 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub ts: String,
    pub level: LogLevel,
    pub repo: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy)]
enum Part {
    Time,
    Level(LogLevel),
    Repo,
    Message,
}

type Row = Vec<(String, Part)>;

impl LogEntry {
    fn rows(&self, width: usize) -> Vec<Row> {
        let labels = vec![
            (format!("[{}] ", self.ts), Part::Time),
            (
                format!("[{:<7}] ", self.level.as_str()),
                Part::Level(self.level),
            ),
            (format!("[{}] ", self.repo), Part::Repo),
        ];
        let used: usize = labels.iter().map(|(text, _)| text.width()).sum();
        let beside = width >= used + MIN_MESSAGE_WIDTH;
        let indent = if beside { used } else { NARROW_INDENT };

        let mut rows = vec![labels];
        for (index, line) in wrap(&self.message, width.saturating_sub(indent))
            .into_iter()
            .enumerate()
        {
            if index == 0 && beside {
                rows[0].push((line, Part::Message));
            } else {
                rows.push(vec![
                    (" ".repeat(indent), Part::Message),
                    (line, Part::Message),
                ]);
            }
        }
        rows
    }
}

#[derive(Debug, Clone)]
pub struct LogRing {
    entries: VecDeque<LogEntry>,
    pub filter: Option<LogLevel>,
    pub auto_scroll: bool,
    /// Rows between the end of the log and the end of the view.
    pub scroll_offset: usize,
    /// Entries added since the last render while the view was held still.
    unseen: usize,
}

impl Default for LogRing {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            filter: None,
            auto_scroll: true,
            scroll_offset: 0,
            unseen: 0,
        }
    }
}

impl LogRing {
    pub fn push(
        &mut self,
        ts: impl Into<String>,
        level: LogLevel,
        repo: impl Into<String>,
        raw: &str,
    ) {
        let ctx = RedactContext::from_env();
        let cleaned = redact(&clean(raw), &ctx).to_string();
        let entry = LogEntry {
            ts: clean(&ts.into()),
            level,
            repo: {
                let r = clean(&repo.into());
                if r.is_empty() { "x-repo".into() } else { r }
            },
            message: cleaned,
        };
        self.entries.push_back(entry);
        while self.entries.len() > MAX_LOG_ENTRIES {
            self.entries.pop_front();
        }
        if self.auto_scroll {
            self.scroll_offset = 0;
        } else {
            self.unseen = (self.unseen + 1).min(self.entries.len());
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.scroll_offset = 0;
        self.unseen = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn set_filter(&mut self, filter: Option<LogLevel>) {
        self.filter = filter;
        self.scroll_offset = 0;
        self.unseen = 0;
    }

    pub fn toggle_auto_scroll(&mut self) {
        self.auto_scroll = !self.auto_scroll;
        if self.auto_scroll {
            self.follow();
        }
    }

    pub fn scroll(&mut self, delta: isize) {
        if delta > 0 {
            self.auto_scroll = false;
            self.scroll_offset = self.scroll_offset.saturating_add(delta as usize);
        } else {
            self.scroll_offset = self.scroll_offset.saturating_sub((-delta) as usize);
            if self.scroll_offset == 0 {
                self.follow();
            }
        }
    }

    fn follow(&mut self) {
        self.auto_scroll = true;
        self.scroll_offset = 0;
        self.unseen = 0;
    }

    fn shows(&self, entry: &LogEntry, repo_scope: &str) -> bool {
        self.filter.is_none_or(|level| entry.level == level)
            && (repo_scope == "ALL" || entry.repo == repo_scope || entry.repo == "x-repo")
    }

    pub fn visible<'a>(&'a self, repo_scope: &str) -> Vec<&'a LogEntry> {
        self.entries
            .iter()
            .filter(|entry| self.shows(entry, repo_scope))
            .collect()
    }

    /// The rows to draw, top first. Only entries from the end of the log up to the
    /// top of the view are laid out.
    fn rows_in_view(&mut self, repo_scope: &str, width: usize, height: usize) -> Vec<Row> {
        let unseen = std::mem::take(&mut self.unseen);
        let mut offset = self.scroll_offset;
        let mut from_end: Vec<Row> = Vec::new();
        for (age, entry) in self.entries.iter().rev().enumerate() {
            if age >= unseen && from_end.len() >= offset.saturating_add(height) {
                break;
            }
            if !self.shows(entry, repo_scope) {
                continue;
            }
            let rows = entry.rows(width);
            if age < unseen {
                offset = offset.saturating_add(rows.len());
            }
            from_end.extend(rows.into_iter().rev());
        }
        self.scroll_offset = offset.min(from_end.len().saturating_sub(height));
        let mut view: Vec<Row> = from_end
            .into_iter()
            .skip(self.scroll_offset)
            .take(height)
            .collect();
        view.reverse();
        view
    }
}

pub fn render_logs(
    area: Rect,
    buf: &mut Buffer,
    ring: &mut LogRing,
    repo_scope: &str,
    palette: &Palette,
    focused: bool,
    hits: &mut HitMap,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let header_bg = Style::default().bg(palette.bg_header).fg(palette.amber);
    for x in area.x..area.right() {
        buf[(x, area.y)].set_symbol(" ").set_style(header_bg);
    }
    let title_style = if focused {
        header_bg.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        header_bg.add_modifier(Modifier::BOLD)
    };
    let mut x = area.x + 1;
    let title = "REAL-TIME AGENT LOGS";
    buf.set_stringn(
        x,
        area.y,
        title,
        usize::from(area.right().saturating_sub(x)),
        title_style,
    );
    x = x.saturating_add(title.len() as u16 + 1);

    if repo_scope != "ALL" && x + 10 < area.right() {
        let badge = format!("[REPO:{repo_scope}]");
        buf.set_stringn(
            x,
            area.y,
            &badge,
            usize::from(area.right().saturating_sub(x)),
            Style::default().bg(palette.bg_header).fg(palette.cyan),
        );
        x = x.saturating_add(badge.len() as u16 + 1);
    }

    let filter_labels: [(&str, Option<LogLevel>); 6] = [
        ("ALL", None),
        ("INFO", Some(LogLevel::Info)),
        ("HANDOFF", Some(LogLevel::Handoff)),
        ("QUERY", Some(LogLevel::Query)),
        ("WARN", Some(LogLevel::Warn)),
        ("ERROR", Some(LogLevel::Error)),
    ];
    for (idx, (label, level)) in filter_labels.into_iter().enumerate() {
        let tag = format!("[{label}]");
        let w = tag.len() as u16;
        if x + w + 1 > area.right() {
            break;
        }
        let active = ring.filter == level;
        let style = if active {
            Style::default()
                .bg(palette.bg_void)
                .fg(palette.amber)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(palette.bg_header).fg(palette.slate)
        };
        buf.set_stringn(x, area.y, &tag, usize::from(w), style);
        hits.push(Rect::new(x, area.y, w, 1), Hit::Row(10_000 + idx));
        x = x.saturating_add(w + 1);
    }

    let auto_tag = if ring.auto_scroll {
        "[AUTO:ON]"
    } else {
        "[AUTO:OFF]"
    };
    let auto_w = auto_tag.len() as u16;
    if area.right() > x + auto_w {
        let ax = area.right() - auto_w - 1;
        let style = if ring.auto_scroll {
            Style::default().bg(palette.bg_header).fg(palette.emerald)
        } else {
            Style::default().bg(palette.bg_header).fg(palette.slate)
        };
        buf.set_stringn(ax, area.y, auto_tag, usize::from(auto_w), style);
        hits.push(Rect::new(ax, area.y, auto_w, 1), Hit::Row(10_099));
    }

    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let bg = Style::default().bg(palette.bg_void).fg(palette.white);
    for y in body.y..body.bottom() {
        for bx in body.x..body.right() {
            buf[(bx, y)].set_symbol(" ").set_style(bg);
        }
    }

    let items = ring.visible(repo_scope);
    let max_rows = usize::from(body.height);
    if max_rows == 0 || items.is_empty() {
        if max_rows > 0 {
            buf.set_stringn(
                body.x + 1,
                body.y,
                "No logs in current scope.",
                usize::from(body.width.saturating_sub(2)),
                Style::default().bg(palette.bg_void).fg(palette.slate),
            );
        }
        return;
    }

    let width = usize::from(body.width.saturating_sub(1)).max(1);
    let height = usize::from(body.height);
    for (y, row) in (body.y..).zip(ring.rows_in_view(repo_scope, width, height)) {
        let mut x = body.x + 1;
        for (text, part) in row {
            let style = match part {
                Part::Time => bg.fg(palette.slate),
                Part::Level(level) => bg
                    .fg(level_color(level, palette))
                    .add_modifier(Modifier::BOLD),
                Part::Repo => bg.fg(palette.cyan),
                Part::Message => bg,
            };
            let room = usize::from(body.right().saturating_sub(x));
            (x, _) = buf.set_stringn(x, y, &text, room, style);
        }
    }
}

fn level_color(level: LogLevel, palette: &Palette) -> Color {
    match level {
        LogLevel::Info => palette.emerald,
        LogLevel::Handoff => palette.cyan,
        LogLevel::Query => palette.amber,
        LogLevel::Warn => palette.yellow,
        LogLevel::Error => palette.crimson,
    }
}
