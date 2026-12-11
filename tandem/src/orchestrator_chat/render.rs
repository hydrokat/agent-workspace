use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::factory::sdk::status::AgentState;
use crate::ui::hits::{Hit, plain, seg};
use crate::ui::text::truncate_to_width;

use super::app::{ChatApp, Focus};

const NARROW: u16 = 80;
const MAX_INPUT_LINES: usize = 6;

/// Breaks text into rows of at most `width` columns, preferring spaces.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.replace('\t', "    ").split('\n') {
        let mut row = String::new();
        let mut cols = 0;
        for c in line.chars() {
            let w = c.width().unwrap_or(0);
            if cols + w > width && !row.is_empty() {
                let carry = match row.rfind(' ') {
                    Some(at) if c != ' ' && at > 0 => row.split_off(at + 1),
                    _ => String::new(),
                };
                rows.push(std::mem::replace(&mut row, carry));
                cols = row.width();
            }
            row.push(c);
            cols += w;
        }
        rows.push(row);
    }
    rows
}

fn glyph(kind: &str) -> (&'static str, Style) {
    let plain = Style::default();
    match kind {
        "user" => ("you ▸ ", plain.add_modifier(Modifier::BOLD)),
        "assistant" => ("◆ ", plain),
        "tool" => ("⚙ ", plain.fg(Color::Cyan)),
        "tool_error" | "error" => ("✗ ", plain.fg(Color::Red)),
        "permission_requested" => ("? ", plain.fg(Color::Yellow)),
        "notice" => ("! ", plain.fg(Color::Yellow)),
        "permission_decided" | "permission_auto" => ("✓ ", plain.fg(Color::DarkGray)),
        "init" => ("▸ session ", plain.fg(Color::DarkGray)),
        _ => ("· ", plain.fg(Color::DarkGray)),
    }
}

fn state_text(state: AgentState) -> String {
    let mark = match state {
        AgentState::Starting => "◌",
        AgentState::Running => "●",
        AgentState::Idle => "○",
        AgentState::AwaitingInput => "?",
        AgentState::Interrupted => "‖",
        AgentState::Completed => "✓",
        AgentState::Stopped => "■",
        AgentState::Failed => "✗",
    };
    format!("{mark} {}", state.label())
}

fn put(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) {
    buf.set_string(x, y, truncate_to_width(text, width as usize), style);
}

impl ChatApp {
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.hits.clear();
        if area.width < 10 || area.height < 6 {
            put(
                buf,
                area.x,
                area.y,
                area.width,
                "too small",
                Style::default(),
            );
            return;
        }
        let input_rows = self.input_rows(area.width.saturating_sub(4) as usize);
        let input_height =
            (input_rows.0.len().min(MAX_INPUT_LINES) as u16 + 2).min(area.height.saturating_sub(3));
        let transcript = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height - 2 - input_height,
        );
        let input = Rect::new(area.x, transcript.bottom(), area.width, input_height);

        self.header(Rect::new(area.x, area.y, area.width, 1), buf);
        self.transcript(transcript, buf);
        self.input_box(input, input_rows, buf);
        self.status_line(Rect::new(area.x, area.bottom() - 1, area.width, 1), buf);
        if self.chat.pending().is_some() {
            self.prompt_box(transcript, buf);
        }
    }

    fn header(&self, line: Rect, buf: &mut Buffer) {
        let status = self.chat.status();
        let cost = status
            .cost_usd
            .map_or("cost n/a".to_string(), |c| format!("${c:.2}"));
        let text = if line.width < NARROW {
            format!("{} · {} · {cost}", state_text(status.state), status.model)
        } else {
            format!(
                "Orchestrator · idea {} \"{}\" · claude {} · auth: {} · {cost}",
                self.chat.idea_id(),
                self.title,
                status.model,
                status.auth_mode.label(),
            )
        };
        let style = Style::default().add_modifier(Modifier::REVERSED);
        buf.set_style(line, style);
        put(buf, line.x, line.y, line.width, &text, style);
    }

    fn transcript(&mut self, area: Rect, buf: &mut Buffer) {
        self.hits.push(area, Hit::Cmd(0));
        let height = area.height as usize;
        let width = area.width.saturating_sub(1) as usize;
        let wanted = height + self.scroll;
        let mut rows: Vec<(String, Style)> = Vec::new();
        let mut laid_out = 0;
        for entry in self.chat.entries().iter().rev() {
            if rows.len() >= wanted {
                break;
            }
            laid_out += 1;
            let (mark, style) = glyph(&entry.kind);
            let indent = mark.width();
            let wrapped = wrap(&entry.detail, width.saturating_sub(indent));
            for (i, row) in wrapped.iter().enumerate().rev() {
                let lead = if i == 0 {
                    mark.to_string()
                } else {
                    " ".repeat(indent)
                };
                rows.push((format!("{lead}{row}"), style));
            }
        }
        self.laid_out = laid_out;
        if rows.is_empty() {
            let hint = "No messages yet. Type /idea <text> to start.";
            put(
                buf,
                area.x,
                area.y,
                area.width,
                hint,
                Style::default().fg(Color::DarkGray),
            );
            return;
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(height));
        let visible: Vec<&(String, Style)> = rows.iter().skip(self.scroll).take(height).collect();
        let top = area.bottom() - visible.len() as u16;
        for (i, (row, style)) in visible.iter().rev().enumerate() {
            put(buf, area.x, top + i as u16, area.width, row, *style);
        }
    }

    /// The input as screen rows plus the cursor's row and column within them.
    fn input_rows(&self, width: usize) -> (Vec<String>, usize, usize) {
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (i, line) in self.input.lines.iter().enumerate() {
            let before: String = line.chars().take(self.input.cursor_col).collect();
            let chunks = hard_wrap(line, width);
            if i == self.input.cursor_row {
                let head = hard_wrap(&before, width);
                cursor = (
                    rows.len() + head.len() - 1,
                    head.last().map_or(0, |s| s.width()),
                );
            }
            rows.extend(chunks);
        }
        (rows, cursor.0, cursor.1)
    }

    fn input_box(&mut self, area: Rect, rows: (Vec<String>, usize, usize), buf: &mut Buffer) {
        let focused = self.focus == Focus::Input && self.chat.pending().is_none();
        let border = if focused {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let block = Block::default().borders(Borders::ALL).border_style(border);
        let inner = block.inner(area);
        block.render(area, buf);
        self.hits.push(area, Hit::Cmd(0));
        if inner.height == 0 {
            return;
        }
        put(buf, inner.x, inner.y, 2, "> ", border);
        let (rows, cursor_row, cursor_col) = rows;
        let x = inner.x + 2;
        let width = inner.width.saturating_sub(2);
        if self.input.text().is_empty() {
            let hint = "type a message… (Enter send · Ctrl-J newline · Esc interrupt)";
            put(
                buf,
                x,
                inner.y,
                width,
                hint,
                Style::default().fg(Color::DarkGray),
            );
        }
        let skip = cursor_row.saturating_sub(inner.height.saturating_sub(1) as usize);
        for (i, row) in rows
            .iter()
            .skip(skip)
            .take(inner.height as usize)
            .enumerate()
        {
            put(buf, x, inner.y + i as u16, width, row, Style::default());
        }
        let (cx, cy) = (x + cursor_col as u16, inner.y + (cursor_row - skip) as u16);
        if focused && cx < inner.right() && cy < inner.bottom() {
            buf.set_style(
                Rect::new(cx, cy, 1, 1),
                Style::default().add_modifier(Modifier::REVERSED),
            );
        }
    }

    fn status_line(&mut self, line: Rect, buf: &mut Buffer) {
        let status = self.chat.status();
        let style = Style::default().fg(Color::DarkGray);
        if let Some(notice) = &self.notice {
            put(
                buf,
                line.x,
                line.y,
                line.width,
                notice,
                Style::default().fg(Color::Yellow),
            );
            return;
        }
        let mut parts = vec![plain(format!("state: {}", state_text(status.state)))];
        if status.state.is_terminal() {
            parts.push(plain("relaunch it from the Agents view"));
            parts.push(seg("Ctrl-C close", Hit::ctrl('c')));
        } else {
            if let Some(id) = &status.session_id {
                parts.push(plain(format!(
                    "session {}",
                    id.chars().take(8).collect::<String>()
                )));
            }
            parts.push(plain(format!(
                "{}k in / {}k out",
                status.input_tokens.unwrap_or(0) / 1000,
                status.output_tokens.unwrap_or(0) / 1000
            )));
            parts.push(seg("Esc interrupt", Hit::key(KeyCode::Esc)));
            parts.push(seg("PgUp", Hit::key(KeyCode::PageUp)));
            parts.push(seg("PgDn", Hit::key(KeyCode::PageDown)));
        }
        self.hits.put_hints(buf, line, &parts, " · ", style);
    }

    fn prompt_box(&mut self, within: Rect, buf: &mut Buffer) {
        let Some(request) = self.chat.pending() else {
            return;
        };
        let width = if within.width < NARROW {
            within.width
        } else {
            within.width.saturating_sub(8).min(100)
        };
        let body = wrap(
            &crate::sanitize::clean(&request.input_summary),
            width.saturating_sub(2) as usize,
        );
        let title = format!(" Permission needed: {} ", request.tool);
        let height = (body.len() as u16 + 4).min(within.height).max(5);
        let area = Rect::new(
            within.x + (within.width - width) / 2,
            within.bottom().saturating_sub(height),
            width,
            height.min(within.height),
        );
        Clear.render(area, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(Style::default().fg(Color::Yellow));
        let inner = block.inner(area);
        block.render(area, buf);
        if inner.height == 0 {
            return;
        }
        let room = inner.height.saturating_sub(2) as usize;
        self.modal_scroll = self.modal_scroll.min(body.len().saturating_sub(room));
        for (i, row) in body.iter().skip(self.modal_scroll).take(room).enumerate() {
            put(
                buf,
                inner.x,
                inner.y + i as u16,
                inner.width,
                row,
                Style::default(),
            );
        }
        let hidden = body.len().saturating_sub(self.modal_scroll + room);
        if hidden > 0 && inner.height >= 2 {
            let warning = format!("⚠ {hidden} more lines — PgDn to read them");
            put(
                buf,
                inner.x,
                inner.bottom() - 2,
                inner.width,
                &warning,
                Style::default().fg(Color::Yellow),
            );
        }
        self.hits.put_hints(
            buf,
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            &[
                seg("[a] allow once", Hit::ch('a')),
                seg("[A] always (this session)", Hit::ch('A')),
                seg("[d/esc] deny", Hit::ch('d')),
            ],
            "  ",
            Style::default().add_modifier(Modifier::BOLD),
        );
    }
}

fn hard_wrap(line: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = vec![String::new()];
    let mut cols = 0;
    for c in line.chars() {
        let w = c.width().unwrap_or(0);
        if cols + w > width {
            rows.push(String::new());
            cols = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(c);
        }
        cols += w;
    }
    rows
}
