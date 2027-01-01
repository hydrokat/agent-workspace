//! Rendering for the planning browser window.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::app::PlanningApp;
use super::data::PlanningTab;
use crate::factory::redact::{RedactContext, redact};
use crate::sanitize::clean;
use crate::ui::reader::ReaderTheme;
use crate::ui::text::{truncate_to_width, wrap_ranges};

const ROW_HEIGHT: u16 = 2;

#[derive(Clone, Copy)]
enum TabDetail {
    Counts,
    Names,
    Numbers,
}

impl PlanningApp {
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.tab_hits.clear();
        self.row_hits.clear();
        self.btn_comment_hit = None;
        self.btn_reload_hit = None;
        self.btn_delete_hit = None;
        if area.height < 6 || area.width < 28 {
            self.confirming = None;
            buf.set_string(
                area.x,
                area.y,
                truncate_to_width("Specs, Tasks & Sprints", area.width as usize),
                Style::default().add_modifier(Modifier::BOLD),
            );
            self.render_reader(area, buf);
            return;
        }
        let w = area.width as usize;

        let mode = if self.snapshot.store_mode {
            "[store]"
        } else {
            "[files]"
        };
        let title = format!("Specs, Tasks & Sprints {mode}");
        buf.set_string(
            area.x,
            area.y,
            truncate_to_width(&title, w),
            Style::default().add_modifier(Modifier::BOLD),
        );
        let hint = "Esc back";
        if w > title.width() + hint.width() + 2 {
            buf.set_string(
                area.x + (w - hint.width()) as u16,
                area.y,
                hint,
                Style::default().fg(Color::DarkGray),
            );
        }

        self.render_tabs(area, area.y + 1, buf);

        let sep_y = area.y + 2;
        buf.set_string(
            area.x,
            sep_y,
            "─".repeat(w),
            Style::default().fg(Color::DarkGray),
        );

        let footer_y = area.y + area.height - 1;
        let body_top = sep_y + 1;
        let body_h = footer_y.saturating_sub(body_top);
        let list_w = (area.width * 36 / 100)
            .max(24)
            .min(area.width.saturating_sub(24));
        let div_x = area.x + list_w;
        self.list_area = Rect::new(area.x, body_top, list_w, body_h);
        self.detail_area = Rect::new(
            div_x + 1,
            body_top,
            area.width.saturating_sub(list_w + 1),
            body_h,
        );

        for y in body_top..footer_y {
            buf[(div_x, y)]
                .set_symbol("│")
                .set_style(Style::default().fg(Color::DarkGray));
        }

        self.render_list(self.list_area, buf);
        self.render_detail(self.detail_area, buf);
        self.render_footer(area.x, footer_y, area.width, buf);
        self.render_reader(area, buf);
    }

    /// The tab names, shortened as far as the pane needs: first without counts,
    /// then as bare numbers beside the open tab.
    fn render_tabs(&mut self, area: Rect, y: u16, buf: &mut Buffer) {
        let labels = |detail: TabDetail| -> Vec<String> {
            PlanningTab::ALL
                .into_iter()
                .enumerate()
                .map(|(idx, tab)| {
                    let active = self.tab == tab;
                    let number = idx + 1;
                    let name = match detail {
                        TabDetail::Counts => format!(
                            "{number} {} ({})",
                            tab.label(),
                            self.snapshot.items(tab).len()
                        ),
                        TabDetail::Numbers if !active => number.to_string(),
                        _ => format!("{number} {}", tab.label()),
                    };
                    if active {
                        format!("[{name}]")
                    } else {
                        format!(" {name} ")
                    }
                })
                .collect()
        };
        let fits = |labels: &[String]| {
            labels.iter().map(|l| l.width() + 1).sum::<usize>() <= usize::from(area.width) + 1
        };
        let texts = [TabDetail::Counts, TabDetail::Names]
            .into_iter()
            .map(labels)
            .find(|texts| fits(texts))
            .unwrap_or_else(|| labels(TabDetail::Numbers));

        let mut x = area.x;
        for (tab, text) in PlanningTab::ALL.into_iter().zip(texts) {
            let width = text.width() as u16;
            let style = if self.tab == tab {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::default().fg(Color::Cyan)
            };
            buf.set_string(x, y, &text, style);
            self.tab_hits.push((Rect::new(x, y, width, 1), tab));
            x = x.saturating_add(width + 1);
        }
    }

    fn render_reader(&mut self, area: Rect, buf: &mut Buffer) {
        if let Some((_, reader)) = self.reader.as_mut() {
            reader.render(area, buf, &ReaderTheme::default());
        }
    }

    fn render_list(&mut self, area: Rect, buf: &mut Buffer) {
        let len = self.items().len();
        if len == 0 {
            let message = if self.tab.needs_store() && !self.snapshot.store_mode {
                "Needs the workspace store."
            } else {
                "No items found."
            };
            buf.set_string(
                area.x + 1,
                area.y,
                truncate_to_width(message, area.width.saturating_sub(2) as usize),
                Style::default().fg(Color::DarkGray),
            );
            return;
        }
        let visible = (area.height / ROW_HEIGHT).max(1) as usize;
        if self.selected < self.list_scroll {
            self.list_scroll = self.selected;
        } else if self.selected >= self.list_scroll + visible {
            self.list_scroll = self.selected + 1 - visible;
        }
        let scroll = self.list_scroll;
        let selected = self.selected;
        let rows: Vec<(usize, String, String, Color)> = self
            .snapshot
            .items(self.tab)
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible)
            .map(|(offset, item)| {
                let status_color = match item.status.to_ascii_lowercase().as_str() {
                    "done" | "closed" | "completed" => Color::Green,
                    "blocked" => Color::Red,
                    "in progress" | "active" | "open" => Color::Yellow,
                    _ => Color::Cyan,
                };
                let prefix = if offset == selected { "▶ " } else { "  " };
                let line1 = format!("{prefix}{}", clean(&item.title));
                let line2 = format!("  {} · {}", clean(&item.status), clean(&item.subtitle));
                (offset, line1, line2, status_color)
            })
            .collect();

        let lw = area.width as usize;
        for (offset, line1, line2, status_color) in rows {
            let y = area.y + (offset - scroll) as u16 * ROW_HEIGHT;
            let row_style = if offset == selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            buf.set_string(area.x, y, truncate_to_width(&line1, lw), row_style);
            if y + 1 < area.bottom() {
                buf.set_string(
                    area.x,
                    y + 1,
                    truncate_to_width(&line2, lw),
                    if offset == selected {
                        row_style
                    } else {
                        Style::default().fg(status_color)
                    },
                );
            }
            self.row_hits
                .push((Rect::new(area.x, y, area.width, ROW_HEIGHT), offset));
        }
    }

    fn render_detail(&mut self, area: Rect, buf: &mut Buffer) {
        if area.width < 8 || area.height == 0 {
            return;
        }
        let Some(item) = self.current_item() else {
            buf.set_string(
                area.x + 1,
                area.y,
                "Select an item to view details.",
                Style::default().fg(Color::DarkGray),
            );
            return;
        };
        let dw = area.width.saturating_sub(2) as usize;
        let ctx = RedactContext::from_env();
        let mut lines: Vec<(String, Style)> = vec![
            (
                clean(&item.title),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            (
                format!(
                    "Status: {}  ·  {}",
                    clean(&item.status),
                    clean(&item.doc_id)
                ),
                Style::default().fg(Color::Cyan),
            ),
            ("─".repeat(dw), Style::default().fg(Color::DarkGray)),
        ];
        if !item.comments.is_empty() {
            lines.push((
                format!("Review Comments ({})", item.comments.len()),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ));
            for c in &item.comments {
                lines.push((format!("  • {c}"), Style::default().fg(Color::Yellow)));
            }
            lines.push(("─".repeat(dw), Style::default().fg(Color::DarkGray)));
        }
        for raw in item.body.lines() {
            let safe = redact(&clean(raw), &ctx).to_string();
            let style = if safe.starts_with('#') {
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push((safe, style));
        }

        let rows: Vec<(String, Style)> = lines
            .into_iter()
            .flat_map(|(text, style)| {
                let text = text.replace('\t', "    ");
                wrap_ranges(&text, dw)
                    .into_iter()
                    .map(|range| (text[range].to_string(), style))
                    .collect::<Vec<_>>()
            })
            .collect();
        self.detail_scroll = self
            .detail_scroll
            .min(rows.len().saturating_sub(usize::from(area.height)));
        for (i, (text, style)) in rows
            .into_iter()
            .skip(self.detail_scroll)
            .take(area.height as usize)
            .enumerate()
        {
            buf.set_string(
                area.x + 1,
                area.y + i as u16,
                truncate_to_width(&text, dw),
                style,
            );
        }
    }

    fn render_footer(&mut self, x: u16, y: u16, width: u16, buf: &mut Buffer) {
        if let Some(item) = &self.confirming {
            let kind = match item.tab {
                PlanningTab::Ideas => "idea",
                _ => "report",
            };
            let answer = "? y delete · n keep";
            let room = usize::from(width)
                .saturating_sub(answer.width() + kind.width() + "Delete  \"\"".len());
            let prompt = format!(
                "Delete {kind} \"{}\"{answer}",
                truncate_to_width(&clean(&item.title), room)
            );
            buf.set_string(
                x,
                y,
                truncate_to_width(&prompt, usize::from(width)),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            );
            return;
        }
        if self.commenting {
            let prompt = format!(
                "Comment> {}_  (Enter save · Esc cancel)",
                clean(&self.comment_input)
            );
            buf.set_string(
                x,
                y,
                truncate_to_width(&prompt, width as usize),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );
            return;
        }
        let comment_btn = "[c Comment]";
        let reload_btn = "[r Reload]";
        buf.set_string(x, y, comment_btn, Style::default().fg(Color::Cyan));
        self.btn_comment_hit = Some(Rect::new(x, y, comment_btn.len() as u16, 1));
        let mut rx = x + comment_btn.len() as u16 + 1;
        if self.tab.needs_store() {
            let delete_btn = "[d Delete]";
            buf.set_string(rx, y, delete_btn, Style::default().fg(Color::Cyan));
            self.btn_delete_hit = Some(Rect::new(rx, y, delete_btn.len() as u16, 1));
            rx += delete_btn.len() as u16 + 1;
        }
        buf.set_string(rx, y, reload_btn, Style::default().fg(Color::Cyan));
        self.btn_reload_hit = Some(Rect::new(rx, y, reload_btn.len() as u16, 1));
        let msg_x = rx + reload_btn.len() as u16 + 2;
        if msg_x < x + width {
            let msg = self
                .status_msg
                .as_deref()
                .unwrap_or("Enter open · ↑↓ select · J/K scroll · Tab/1-5 switch · q quit");
            buf.set_string(
                msg_x,
                y,
                truncate_to_width(msg, (x + width - msg_x) as usize),
                Style::default().fg(Color::DarkGray),
            );
        }
    }
}
