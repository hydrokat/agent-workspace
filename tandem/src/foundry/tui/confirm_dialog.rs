//! A dialog over any tab whose effect runs once the user types CONFIRM.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::dashboard::DashboardEffect;
use super::theme::Palette;
use crate::sanitize::clean;

const WORD: &str = "CONFIRM";
const WIDTH: u16 = 72;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub title: String,
    pub lines: Vec<String>,
    pub confirm: DashboardEffect,
    pub input: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogAction {
    None,
    Close,
    Confirm,
}

/// `text` in lines of at most `width` characters, broken between words where it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        if !line.is_empty() && line.chars().count() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut line));
        }
        while word.len() > width {
            lines.push(word.drain(..width).collect());
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.extend(word);
    }
    lines.push(line);
    lines
}

impl ConfirmDialog {
    pub fn new(title: String, lines: Vec<String>, confirm: DashboardEffect) -> Self {
        Self {
            title,
            lines,
            confirm,
            input: String::new(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Esc => return DialogAction::Close,
            KeyCode::Enter if self.input.trim() == WORD => return DialogAction::Confirm,
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) if self.input.chars().count() < WORD.len() * 2 => self.input.push(c),
            _ => {}
        }
        DialogAction::None
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, p: &Palette) {
        let width = WIDTH.min(area.width);
        if width < 20 || area.height < 6 {
            return;
        }
        let text_width = usize::from(width - 4);
        let mut body: Vec<String> = self
            .lines
            .iter()
            .flat_map(|line| wrap(&clean(line), text_width))
            .collect();
        body.truncate(usize::from(area.height - 5));
        let height = (body.len() as u16 + 5).min(area.height);
        let bounds = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        Clear.render(bounds, buf);
        let base = Style::default().bg(p.bg_panel).fg(p.white);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().bg(p.bg_panel).fg(p.crimson))
            .style(base)
            .title(format!(" {} ", clean(&self.title)));
        let inner = block.inner(bounds);
        block.render(bounds, buf);
        for (row, line) in body.iter().enumerate() {
            buf.set_stringn(inner.x + 1, inner.y + row as u16, line, text_width, base);
        }
        let prompt = format!("Type {WORD}: {}_", clean(&self.input));
        buf.set_stringn(
            inner.x + 1,
            inner.bottom() - 2,
            &prompt,
            text_width,
            base.fg(p.crimson).add_modifier(Modifier::BOLD),
        );
        buf.set_stringn(
            inner.x + 1,
            inner.bottom() - 1,
            "Enter confirm · Esc go back",
            text_width,
            base.fg(p.slate),
        );
    }
}
