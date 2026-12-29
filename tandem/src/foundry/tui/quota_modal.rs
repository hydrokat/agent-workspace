use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::footer::{QuotaBreakdown, is_quota_warning, thousands};
use super::telemetry::ascii_bar;
use super::theme::Palette;
use crate::sanitize::clean;
use crate::ui::hits::HitMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaModalAction {
    None,
    Close,
}

#[derive(Debug, Clone, Default)]
pub struct QuotaModal {
    scroll: usize,
    last_bounds: Rect,
}

impl QuotaModal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> QuotaModalAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('t') | KeyCode::Char('T') => QuotaModalAction::Close,
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll = self.scroll.saturating_sub(1);
                QuotaModalAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1);
                QuotaModalAction::None
            }
            _ => QuotaModalAction::None,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent, _hits: &HitMap) -> QuotaModalAction {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(1);
                QuotaModalAction::None
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_add(1);
                QuotaModalAction::None
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let b = self.last_bounds;
                let inside = mouse.column >= b.x
                    && mouse.column < b.right()
                    && mouse.row >= b.y
                    && mouse.row < b.bottom();
                if inside {
                    QuotaModalAction::None
                } else {
                    QuotaModalAction::Close
                }
            }
            _ => QuotaModalAction::None,
        }
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        breakdown: &QuotaBreakdown,
        p: &Palette,
    ) {
        if area.width < 16 || area.height < 8 {
            self.last_bounds = Rect::default();
            return;
        }
        let desired_w = 58u16.min(area.width.saturating_sub(2));
        let desired_h = 18u16.min(area.height.saturating_sub(2));
        let x = area.x + (area.width.saturating_sub(desired_w)) / 2;
        let y = area.y + (area.height.saturating_sub(desired_h)) / 2;
        let bounds = Rect::new(x, y, desired_w, desired_h);
        self.last_bounds = bounds;

        Clear.render(bounds, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().bg(p.bg_panel).fg(p.cyan))
            .style(Style::default().bg(p.bg_panel).fg(p.white))
            .title(" TOKEN QUOTA BREAKDOWN ");
        let inner = block.inner(bounds);
        block.render(bounds, buf);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let compact = inner.width < 46;
        let mut y = inner.y;
        let max_w = usize::from(inner.width);

        let (overall_line, bar_line, status_color) = match breakdown.limit.filter(|&l| l > 0) {
            Some(limit) => {
                let pct = (breakdown.used as f32 / limit as f32) * 100.0;
                let color = if breakdown.used >= limit {
                    p.crimson
                } else if is_quota_warning(breakdown.used, limit) {
                    p.amber
                } else {
                    p.emerald
                };
                let rem = limit.saturating_sub(breakdown.used);
                let flag = if breakdown.used >= limit {
                    " OVER BUDGET"
                } else if is_quota_warning(breakdown.used, limit) {
                    " >=80%"
                } else {
                    ""
                };
                (
                    format!(
                        "OVERALL {} / {} ({:.1}%){flag}",
                        thousands(breakdown.used),
                        thousands(limit),
                        pct.min(999.0)
                    ),
                    format!(
                        "{} Rem: {} · Est ${:.2}",
                        ascii_bar(pct, if compact { 10 } else { 18 }),
                        thousands(rem),
                        breakdown.total_cost_usd
                    ),
                    color,
                )
            }
            None => (
                format!("OVERALL {} tok (no limit set)", thousands(breakdown.used)),
                format!("Est cost: ${:.2}", breakdown.total_cost_usd),
                p.cyan,
            ),
        };
        buf.set_stringn(
            inner.x,
            y,
            &overall_line,
            max_w,
            Style::default()
                .bg(p.bg_panel)
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        );
        y += 1;
        if y < inner.bottom().saturating_sub(1) {
            buf.set_stringn(
                inner.x,
                y,
                &bar_line,
                max_w,
                Style::default().bg(p.bg_panel).fg(p.slate),
            );
            y += 1;
        }
        if y < inner.bottom().saturating_sub(1) {
            buf.set_stringn(
                inner.x,
                y,
                "── PROVIDERS (AVAILABLE / ACTIVE) ──────────",
                max_w,
                Style::default().bg(p.bg_panel).fg(p.amber),
            );
            y += 1;
        }
        for prov in &breakdown.providers {
            if y >= inner.bottom().saturating_sub(1) {
                break;
            }
            let status = if prov.enabled { "ON " } else { "OFF" };
            let line = if compact {
                format!(
                    "{:<12} {:>8} tok {status}",
                    clean(&prov.label),
                    thousands(prov.tokens)
                )
            } else {
                format!(
                    "{:<14} {:>10} tok  ${:>6.2}  {status}",
                    clean(&prov.label),
                    thousands(prov.tokens),
                    prov.cost_usd
                )
            };
            buf.set_stringn(
                inner.x,
                y,
                &line,
                max_w,
                Style::default()
                    .bg(p.bg_panel)
                    .fg(if prov.enabled { p.white } else { p.slate }),
            );
            y += 1;
        }
        if y < inner.bottom().saturating_sub(1) {
            buf.set_stringn(
                inner.x,
                y,
                "── BY AGENT / RUN ──────────────────────────",
                max_w,
                Style::default().bg(p.bg_panel).fg(p.amber),
            );
            y += 1;
        }
        let footer_y = inner.bottom() - 1;
        let visible_rows = footer_y.saturating_sub(y) as usize;
        if breakdown.agents.is_empty() {
            if y < footer_y {
                buf.set_stringn(
                    inner.x,
                    y,
                    "No agent runs recorded yet (0 tokens used).",
                    max_w,
                    Style::default().bg(p.bg_panel).fg(p.slate),
                );
            }
        } else {
            let max_scroll = breakdown.agents.len().saturating_sub(visible_rows);
            self.scroll = self.scroll.min(max_scroll);
            for (idx, agent) in breakdown
                .agents
                .iter()
                .skip(self.scroll)
                .take(visible_rows)
                .enumerate()
            {
                let ry = y + idx as u16;
                let line = if compact {
                    format!(
                        "{:<16} {:>9} tok",
                        clean(&agent.name).chars().take(16).collect::<String>(),
                        thousands(agent.tokens)
                    )
                } else {
                    format!(
                        "{:<18} {:<8} {:>10} tok",
                        clean(&agent.name).chars().take(18).collect::<String>(),
                        clean(&agent.room).chars().take(8).collect::<String>(),
                        thousands(agent.tokens)
                    )
                };
                buf.set_stringn(
                    inner.x,
                    ry,
                    &line,
                    max_w,
                    Style::default().bg(p.bg_panel).fg(p.white),
                );
            }
        }
        buf.set_stringn(
            inner.x,
            footer_y,
            "Up/Down scroll · Esc or click outside close",
            max_w,
            Style::default().bg(p.bg_panel).fg(p.slate),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foundry::tui::footer::{AgentQuotaRow, ProviderQuotaRow};
    use crate::foundry::tui::theme::ThemeName;
    use crossterm::event::KeyModifiers;

    #[test]
    fn quota_modal_renders_providers_agents_and_clamps_tiny_viewports() {
        let breakdown = QuotaBreakdown {
            used: 850_000,
            limit: Some(1_000_000),
            total_cost_usd: 4.12,
            providers: vec![
                ProviderQuotaRow {
                    label: "Claude (SDK)".into(),
                    tokens: 600_000,
                    cost_usd: 3.40,
                    enabled: true,
                },
                ProviderQuotaRow {
                    label: "Gemini (SDK)".into(),
                    tokens: 250_000,
                    cost_usd: 0.72,
                    enabled: true,
                },
                ProviderQuotaRow {
                    label: "Gemini (agy)".into(),
                    tokens: 0,
                    cost_usd: 0.0,
                    enabled: false,
                },
            ],
            agents: vec![AgentQuotaRow {
                name: "Balin Copperbrow".into(),
                room: "FORGE".into(),
                tokens: 600_000,
            }],
        };
        let mut modal = QuotaModal::new();
        let palette = ThemeName::Foundry.palette();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        modal.render(area, &mut buf, &breakdown, &palette);
        let text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("TOKEN QUOTA BREAKDOWN"));
        assert!(text.contains(">=80%"));
        assert!(text.contains("Claude (SDK)"));
        assert!(text.contains("Balin Copperbrow"));
        assert!(!text.contains("sk-"));
        assert!(!text.contains("AIza"));

        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            QuotaModalAction::Close
        );
        for (w, h) in [(0, 0), (14, 6), (20, 8)] {
            let tiny = Rect::new(0, 0, w, h);
            let mut tbuf = Buffer::empty(tiny);
            modal.render(tiny, &mut tbuf, &breakdown, &palette);
        }
    }
}
