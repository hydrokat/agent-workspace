use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::app::{Entry, PrsApp};
use super::format::{checks_text, meta_line, state_glyph};
use crate::prs::{PrState, RepoStatus, StateFilter};
use crate::sanitize::clean;

const ROW_HEIGHT: u16 = 3;
const COMPACT_BELOW: u16 = 60;

fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn put(buf: &mut Buffer, x: u16, y: u16, text: &str, width: usize, style: Style) {
    buf.set_string(x, y, truncate(text, width), style);
}

impl PrsApp {
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.tab_hits.clear();
        self.filter_hits.clear();
        self.row_hits.clear();
        if area.height < 6 || area.width < 20 {
            put(
                buf,
                area.x,
                area.y,
                "Pull Requests",
                area.width as usize,
                Style::default(),
            );
            return;
        }
        let w = area.width as usize;

        let title = "Pull Requests";
        let hint = "Esc back";
        put(
            buf,
            area.x,
            area.y,
            title,
            w,
            Style::default().add_modifier(Modifier::BOLD),
        );
        if w > title.width() + hint.width() + 2 {
            put(
                buf,
                area.x + (w - hint.width()) as u16,
                area.y,
                hint,
                hint.width(),
                Style::default().fg(Color::DarkGray),
            );
        }

        self.render_tabs(area, buf);
        self.render_filter(area, buf);

        let sep_y = area.y + 3;
        put(
            buf,
            area.x,
            sep_y,
            &"─".repeat(w),
            w,
            Style::default().fg(Color::DarkGray),
        );

        let footer_y = area.y + area.height - 1;
        let body_top = sep_y + 1;
        let body_h = footer_y.saturating_sub(body_top);
        self.render_body(area, buf, body_top, body_h);

        let footer = match self.status_msg() {
            Some(msg) => msg.to_string(),
            None => "↑↓ select · Enter open · Tab/←→/1-9 repo · o/c filter · r reload · q quit"
                .to_string(),
        };
        put(
            buf,
            area.x,
            footer_y,
            &footer,
            w,
            Style::default().fg(Color::DarkGray),
        );
    }

    fn render_tabs(&mut self, area: Rect, buf: &mut Buffer) {
        let y = area.y + 1;
        let w = area.width as usize;
        let names: Vec<String> = self.repo_names().iter().map(|n| clean(n)).collect();
        if names.is_empty() {
            return;
        }
        let total: usize = names.iter().map(|n| n.width() + 3).sum();
        if area.width < COMPACT_BELOW || total > w {
            let label = format!(
                "‹ {}/{} {} ›",
                self.active_repo() + 1,
                names.len(),
                names[self.active_repo()]
            );
            put(
                buf,
                area.x,
                y,
                &label,
                w,
                Style::default().add_modifier(Modifier::BOLD),
            );
            self.tab_hits.push((
                Rect::new(area.x, y, 2, 1),
                (self.active_repo() + names.len() - 1) % names.len(),
            ));
            let end = area.x + (label.width().min(w)) as u16;
            self.tab_hits.push((
                Rect::new(end.saturating_sub(2), y, 2, 1),
                (self.active_repo() + 1) % names.len(),
            ));
            return;
        }
        let mut x = area.x;
        for (i, name) in names.iter().enumerate() {
            let active = i == self.active_repo();
            let text = if active {
                format!("[{name}]")
            } else {
                format!(" {name} ")
            };
            let width = text.width() as u16;
            let style = if active {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::default()
            };
            buf.set_string(x, y, &text, style);
            self.tab_hits.push((Rect::new(x, y, width, 1), i));
            x += width + 1;
        }
    }

    fn render_filter(&mut self, area: Rect, buf: &mut Buffer) {
        let y = area.y + 2;
        let mut x = area.x;
        buf.set_string(x, y, "Filter: ", Style::default().fg(Color::DarkGray));
        x += 8;
        for (filter, label) in [(StateFilter::Open, "Open"), (StateFilter::Closed, "Closed")] {
            let mark = if filter == self.filter() {
                "(●)"
            } else {
                "( )"
            };
            let text = format!("{mark} {label}");
            let width = text.width() as u16;
            let style = if filter == self.filter() {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            buf.set_string(x, y, &text, style);
            self.filter_hits.push((Rect::new(x, y, width, 1), filter));
            x += width + 2;
        }
    }

    fn render_body(&mut self, area: Rect, buf: &mut Buffer, top: u16, height: u16) {
        let w = area.width as usize;
        let dim = Style::default().fg(Color::DarkGray);
        if self.repo_names().is_empty() {
            put(
                buf,
                area.x + 1,
                top,
                self.empty_message(),
                w.saturating_sub(1),
                dim,
            );
            return;
        }
        match self.active_entry() {
            None | Some(Entry::Loading) => {
                put(
                    buf,
                    area.x + 1,
                    top,
                    "Loading pull requests…",
                    w.saturating_sub(1),
                    dim,
                );
                return;
            }
            Some(Entry::Loaded(repo)) if repo.status == RepoStatus::Unavailable => {
                put(
                    buf,
                    area.x + 1,
                    top,
                    self.empty_message(),
                    w.saturating_sub(1),
                    dim,
                );
                return;
            }
            Some(Entry::Loaded(repo)) if repo.prs.is_empty() => {
                put(
                    buf,
                    area.x + 1,
                    top,
                    self.empty_message(),
                    w.saturating_sub(1),
                    dim,
                );
                return;
            }
            _ => {}
        }

        let visible = (height / ROW_HEIGHT).max(1) as usize;
        let selected = self.selected();
        let mut scroll = self.scroll();
        if selected < scroll {
            scroll = selected;
        } else if selected >= scroll + visible {
            scroll = selected + 1 - visible;
        }
        self.set_scroll(scroll);

        let now = self.now;
        let rows: Vec<(usize, String, String, char, Color, Color)> = self
            .active_prs()
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible)
            .map(|(i, pr)| {
                let color = match (pr.state, pr.is_draft) {
                    (PrState::Merged, _) => Color::Magenta,
                    (PrState::Closed, _) => Color::Red,
                    (PrState::Open, true) => Color::Gray,
                    (PrState::Open, false) => Color::Green,
                };
                let checks = &pr.checks;
                let checks_color = if checks_text(checks).is_empty() {
                    Color::DarkGray
                } else if checks.failing > 0 {
                    Color::Red
                } else if checks.pending > 0 {
                    Color::Yellow
                } else {
                    Color::Green
                };
                (
                    i,
                    clean(&pr.title),
                    meta_line(pr, now),
                    state_glyph(pr),
                    color,
                    checks_color,
                )
            })
            .collect();

        for (slot, (index, title, meta, glyph, color, _checks_color)) in rows.iter().enumerate() {
            let y = top + slot as u16 * ROW_HEIGHT;
            let is_selected = *index == selected;
            let base = if is_selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            let marker = if is_selected { "▌" } else { " " };
            buf.set_string(area.x, y, marker, base);
            buf.set_string(area.x, y + 1, marker, base);
            buf.set_string(area.x + 1, y, glyph.to_string(), base.fg(*color));
            put(
                buf,
                area.x + 3,
                y,
                title,
                w.saturating_sub(3),
                base.add_modifier(Modifier::BOLD),
            );
            put(
                buf,
                area.x + 3,
                y + 1,
                meta,
                w.saturating_sub(3),
                base.fg(Color::Gray),
            );
            if y + 2 < top + height {
                put(
                    buf,
                    area.x,
                    y + 2,
                    &"─".repeat(w),
                    w,
                    Style::default().fg(Color::DarkGray),
                );
            }
            self.row_hits
                .push((Rect::new(area.x, y, area.width, 2), *index));
        }
    }
}
