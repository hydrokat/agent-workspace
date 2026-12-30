use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Widget};

use super::text::{char_cols, wrap_ranges};
use crate::sanitize::clean;

/// One screen row of a wrapped text: a byte range of one of its lines.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VisualRow {
    line: usize,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextArea {
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub focused: bool,
    pub read_only: bool,
    rows: Vec<VisualRow>,
    /// The width `rows` was laid out for; zero when the text changed since.
    laid_out: usize,
    width: usize,
    scroll: usize,
    /// Whether the next frame scrolls to the cursor.
    follow: bool,
}

impl TextArea {
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
            focused: false,
            read_only: false,
            rows: Vec::new(),
            laid_out: 0,
            width: 0,
            scroll: 0,
            follow: true,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn set_text(&mut self, text: &str) {
        let lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();
        if lines.is_empty() {
            self.lines = vec![String::new()];
        } else {
            self.lines = lines;
        }
        self.cursor_row = self.lines.len() - 1;
        self.cursor_col = self.lines[self.cursor_row].chars().count();
        self.changed();
    }

    /// Loads a text to edit, keeping its last newline, with the cursor at its start.
    pub fn set_document(&mut self, text: &str) {
        self.lines = text.split('\n').map(str::to_string).collect();
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.scroll = 0;
        self.changed();
    }

    fn changed(&mut self) {
        self.laid_out = 0;
        self.follow = true;
    }

    fn cursor_byte(&self) -> usize {
        let line = &self.lines[self.cursor_row];
        line.char_indices()
            .nth(self.cursor_col)
            .map_or(line.len(), |(i, _)| i)
    }

    /// Inserts pasted text. Terminals send a pasted line break as `\r`.
    pub fn insert_str(&mut self, text: &str) {
        if self.read_only {
            return;
        }
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let text = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
        let at = self.cursor_byte();
        let tail = self.lines[self.cursor_row].split_off(at);
        let mut parts = text.split('\n');
        self.lines[self.cursor_row].push_str(parts.next().unwrap_or_default());
        let added: Vec<String> = parts.map(str::to_string).collect();
        let next = self.cursor_row + 1;
        self.cursor_row += added.len();
        self.lines.splice(next..next, added);
        self.cursor_col = self.lines[self.cursor_row].chars().count();
        self.lines[self.cursor_row].push_str(&tail);
        self.changed();
    }

    pub fn handle_key(&mut self, event: &KeyEvent) -> bool {
        let handled = self.apply_key(event);
        if handled {
            self.changed();
        }
        handled
    }

    fn apply_key(&mut self, event: &KeyEvent) -> bool {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }

        if self.read_only
            && matches!(
                event.code,
                KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete
            )
        {
            return false;
        }

        match event.code {
            KeyCode::Char(c) => {
                let current_line = &mut self.lines[self.cursor_row];
                let byte_idx = current_line
                    .char_indices()
                    .nth(self.cursor_col)
                    .map(|(i, _)| i)
                    .unwrap_or(current_line.len());
                current_line.insert(byte_idx, c);
                self.cursor_col += 1;
                true
            }
            KeyCode::Enter => {
                let current_line = &mut self.lines[self.cursor_row];
                let byte_idx = current_line
                    .char_indices()
                    .nth(self.cursor_col)
                    .map(|(i, _)| i)
                    .unwrap_or(current_line.len());
                let tail = current_line.split_off(byte_idx);
                self.cursor_row += 1;
                self.cursor_col = 0;
                self.lines.insert(self.cursor_row, tail);
                true
            }
            KeyCode::Backspace => {
                if self.cursor_col > 0 {
                    let current_line = &mut self.lines[self.cursor_row];
                    let prev_idx = current_line
                        .char_indices()
                        .nth(self.cursor_col - 1)
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    let curr_idx = current_line
                        .char_indices()
                        .nth(self.cursor_col)
                        .map(|(i, _)| i)
                        .unwrap_or(current_line.len());
                    current_line.replace_range(prev_idx..curr_idx, "");
                    self.cursor_col -= 1;
                    true
                } else if self.cursor_row > 0 {
                    let popped = self.lines.remove(self.cursor_row);
                    self.cursor_row -= 1;
                    self.cursor_col = self.lines[self.cursor_row].chars().count();
                    self.lines[self.cursor_row].push_str(&popped);
                    true
                } else {
                    false
                }
            }
            KeyCode::Delete => {
                let at = self.cursor_byte();
                if at < self.lines[self.cursor_row].len() {
                    self.lines[self.cursor_row].remove(at);
                    true
                } else if self.cursor_row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.cursor_row + 1);
                    self.lines[self.cursor_row].push_str(&next);
                    true
                } else {
                    false
                }
            }
            KeyCode::Home => {
                self.cursor_col = 0;
                true
            }
            KeyCode::End => {
                self.cursor_col = self.lines[self.cursor_row].chars().count();
                true
            }
            KeyCode::Left => {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                    true
                } else if self.cursor_row > 0 {
                    self.cursor_row -= 1;
                    self.cursor_col = self.lines[self.cursor_row].chars().count();
                    true
                } else {
                    false
                }
            }
            KeyCode::Right => {
                let line_len = self.lines[self.cursor_row].chars().count();
                if self.cursor_col < line_len {
                    self.cursor_col += 1;
                    true
                } else if self.cursor_row + 1 < self.lines.len() {
                    self.cursor_row += 1;
                    self.cursor_col = 0;
                    true
                } else {
                    false
                }
            }
            KeyCode::Up if self.cursor_row > 0 => {
                self.cursor_row -= 1;
                let line_len = self.lines[self.cursor_row].chars().count();
                self.cursor_col = self.cursor_col.min(line_len);
                true
            }
            KeyCode::Down if self.cursor_row + 1 < self.lines.len() => {
                self.cursor_row += 1;
                let line_len = self.lines[self.cursor_row].chars().count();
                self.cursor_col = self.cursor_col.min(line_len);
                true
            }
            _ => false,
        }
    }

    fn lay_out(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        if self.width == 0 || self.laid_out == self.width {
            return;
        }
        self.rows.clear();
        for (line, text) in self.lines.iter().enumerate() {
            let rows = wrap_ranges(text, self.width);
            self.rows.extend(rows.into_iter().map(|r| VisualRow {
                line,
                start: r.start,
                end: r.end,
            }));
        }
        self.laid_out = self.width;
    }

    /// The screen row and column of the cursor in the wrapped text.
    fn cursor_cell(&self) -> (usize, usize) {
        let at = self.cursor_byte();
        let row = self
            .rows
            .partition_point(|r| (r.line, r.start) <= (self.cursor_row, at))
            .saturating_sub(1);
        let col = self.rows.get(row).map_or(0, |r| {
            self.lines[r.line][r.start..at].chars().map(char_cols).sum()
        });
        (row, col)
    }

    fn put_cursor(&mut self, row: usize, col: usize) {
        let Some(row) = self.rows.get(row.min(self.rows.len().saturating_sub(1))) else {
            return;
        };
        let line = &self.lines[row.line];
        let mut chars = line[..row.start].chars().count();
        let mut used = 0;
        let wraps_on = row.end < line.len();
        let count = line[row.start..row.end].chars().count();
        for (i, c) in line[row.start..row.end].chars().enumerate() {
            used += char_cols(c);
            if used > col || (wraps_on && i + 1 == count) {
                break;
            }
            chars += 1;
        }
        self.cursor_row = row.line;
        self.cursor_col = chars;
        self.follow = true;
    }

    /// Moves the cursor by rows as drawn by the last `render_wrapped`.
    pub fn move_rows(&mut self, rows: isize) {
        self.lay_out();
        let (row, col) = self.cursor_cell();
        self.put_cursor(row.saturating_add_signed(rows), col);
    }

    /// Scrolls the view and leaves the cursor where it is.
    pub fn scroll_rows(&mut self, rows: isize) {
        self.scroll = self.scroll.saturating_add_signed(rows);
        self.follow = false;
    }

    /// Puts the cursor at a cell of the area given to the last `render_wrapped`.
    pub fn click_wrapped(&mut self, col: u16, row: u16) {
        self.lay_out();
        self.put_cursor(self.scroll + usize::from(row), usize::from(col));
        self.focused = true;
    }

    /// The first row in view and the number of rows, for a scroll bar.
    pub fn scroll_state(&self) -> (usize, usize) {
        (self.scroll, self.rows.len())
    }

    /// Draws the text wrapped to `area`, scrolled so that the cursor is in view.
    /// The last column is kept free for a cursor after a full row.
    pub fn render_wrapped(&mut self, area: Rect, buf: &mut Buffer, style: Style) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        self.width = usize::from(area.width).saturating_sub(1).max(1);
        self.lay_out();
        let height = usize::from(area.height);
        let (cursor_row, cursor_col) = self.cursor_cell();
        if self.follow {
            self.scroll = self
                .scroll
                .clamp((cursor_row + 1).saturating_sub(height), cursor_row);
        }
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(height));
        for (i, row) in self.rows.iter().skip(self.scroll).take(height).enumerate() {
            let text = self.lines[row.line][row.start..row.end].replace('\t', " ");
            let y = area.y + i as u16;
            buf.set_stringn(area.x, y, text, usize::from(area.width), style);
            if self.focused && self.scroll + i == cursor_row {
                let x = area.x + (cursor_col as u16).min(area.width - 1);
                buf[(x, y)].set_style(style.add_modifier(Modifier::REVERSED));
            }
        }
    }

    pub fn click_at(
        &mut self,
        col: u16,
        row: u16,
        area_x: u16,
        area_y: u16,
        area_width: u16,
        area_height: u16,
    ) {
        if col >= area_x && col < area_x + area_width && row >= area_y && row < area_y + area_height
        {
            let relative_row = (row - area_y) as usize;
            if relative_row < self.lines.len() {
                self.cursor_row = relative_row;
                let offset = (col - area_x) as usize;
                let line_len = self.lines[self.cursor_row].chars().count();
                self.cursor_col = offset.min(line_len);
                self.focused = true;
            }
        }
    }

    pub fn render_with_block(&self, area: Rect, buf: &mut Buffer, block: Option<Block>) {
        let inner = if let Some(b) = block {
            let inner_area = b.inner(area);
            b.render(area, buf);
            inner_area
        } else {
            area
        };

        if inner.height == 0 || inner.width == 0 {
            return;
        }

        for (row_idx, line) in self.lines.iter().enumerate().take(inner.height as usize) {
            let y = inner.y + row_idx as u16;
            buf.set_stringn(
                inner.x,
                y,
                line,
                inner.width as usize,
                Style::default().fg(Color::White),
            );

            if self.focused && row_idx == self.cursor_row {
                let cursor_x = inner.x + self.cursor_col as u16;
                if cursor_x < inner.x + inner.width {
                    let cursor_char = line.chars().nth(self.cursor_col).unwrap_or(' ');
                    let cursor_style = Style::default()
                        .fg(Color::Black)
                        .bg(Color::White)
                        .add_modifier(Modifier::REVERSED);
                    buf.set_string(cursor_x, y, cursor_char.to_string(), cursor_style);
                }
            }
        }
    }
}
