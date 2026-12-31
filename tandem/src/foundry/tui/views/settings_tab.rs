//! 5-section Settings tab: Theme, Canvas toggles, Automation & Console (CONFIRM-gated
//! auto_merge & reset), Add Repository, plus Orchestrator/Auth/Models/Limits.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{HIT_VIEW_ROW_BASE, fill_void};
use crate::foundry::config::FactoryConfig;
use crate::foundry::tui::theme::{Palette, ThemeName};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const SETTINGS_ROWS: usize = 16;

pub struct SettingsTabState<'a> {
    pub config: &'a FactoryConfig,
    pub auto_merge_unconfirmed: bool,
    pub theme: ThemeName,
    pub show_bubbles: bool,
    pub show_trails: bool,
    pub show_packets: bool,
    pub auto_assign: bool,
    pub selected: usize,
    pub confirm_pending: Option<&'static str>,
    pub confirm_input: &'a str,
    pub repo_input: &'a str,
    pub adding_repo: bool,
    pub typing_gemini_key: bool,
    pub gemini_key_len: usize,
    pub gemini_key_status: &'a str,
    pub agy_status: &'a str,
    pub notice: Option<&'a str>,
    pub palette: &'a Palette,
}

pub fn render_settings_tab(
    area: Rect,
    buf: &mut Buffer,
    state: &SettingsTabState<'_>,
    hits: &mut HitMap,
) {
    let p = state.palette;
    fill_void(area, buf, p);
    if area.height < 4 || area.width < 20 {
        return;
    }

    let rows: [(&str, &str, String); SETTINGS_ROWS] = [
        ("THEME", "Color Palette", state.theme.label().to_string()),
        ("CANVAS", "Speech Bubbles", on_off(state.show_bubbles)),
        ("CANVAS", "Path Trails", on_off(state.show_trails)),
        ("CANVAS", "Corridor Packets", on_off(state.show_packets)),
        ("AUTOMATION", "Auto-Assign Tasks", on_off(state.auto_assign)),
        (
            "AUTOMATION",
            "Auto-Merge (CONFIRM)",
            if state.config.auto_merge && state.auto_merge_unconfirmed {
                "on, not confirmed: nothing merges".to_string()
            } else {
                on_off(state.config.auto_merge)
            },
        ),
        ("CONSOLE", "Clear Logs", "[CLEAR LOGS]".to_string()),
        (
            "CONSOLE",
            "Reset Factory (CONFIRM)",
            "[RESET FACTORY]".to_string(),
        ),
        (
            "REPOS",
            "Add Repository",
            if state.adding_repo {
                format!("> {}_", clean(state.repo_input))
            } else {
                "[+ ADD REPOSITORY]".to_string()
            },
        ),
        ("PROVIDERS", "Claude (SDK)", "[ON]   signed in".to_string()),
        (
            "PROVIDERS",
            "Gemini: SDK API key (1st)",
            format!(
                "{} {} (paid)",
                on_off(state.config.gemini_sdk_enabled),
                clean(state.gemini_key_status)
            ),
        ),
        (
            "PROVIDERS",
            "Gemini: agy (2nd)",
            format!(
                "{} {}",
                on_off(state.config.agy_enabled),
                clean(state.agy_status)
            ),
        ),
        (
            "PROVIDERS",
            "agy permissions (CONFIRM)",
            state.config.agy_permissions.name().to_string(),
        ),
        ("SYSTEM", "Save Session Now", "[SAVE]".to_string()),
        (
            "SYSTEM",
            "Update Foundry & Tandem",
            "[UPDATE (CONFIRM)]".to_string(),
        ),
        ("SYSTEM", "Save & Quit Foundry", "[QUIT]".to_string()),
    ];

    let mut y = area.y;
    buf.set_stringn(
        area.x + 1,
        y,
        "SETTINGS // Enter/Space toggle · ↑/↓ select · Esc back",
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_header)
            .fg(p.amber)
            .add_modifier(Modifier::BOLD),
    );
    y += 1;

    let visible = area.bottom().saturating_sub(3).saturating_sub(y) as usize;
    let start = if visible > 0 && state.selected >= visible {
        (state.selected + 1).saturating_sub(visible)
    } else {
        0
    };
    for (idx, (section, label, val)) in rows.iter().enumerate().skip(start) {
        if y >= area.bottom().saturating_sub(3) {
            break;
        }
        let is_sel = idx == state.selected;
        let bg = if is_sel { p.bg_elevated } else { p.bg_panel };
        let fg = if is_sel { p.amber } else { p.white };
        let line = format!("[{:<10}] {:<26} {val}", section, label);
        buf.set_stringn(
            area.x + 1,
            y,
            &line,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(bg).fg(fg),
        );
        hits.push(
            Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
            Hit::Row(HIT_VIEW_ROW_BASE + idx),
        );
        y += 1;
    }

    if y + 1 < area.bottom() {
        let orch = format!(
            "GUILDMASTER: cli={} model={} | SIGN-IN: {:?} | MAX_WORKERS: {} | BUDGET: {}",
            state.config.orchestrator.cli.as_deref().unwrap_or("unset"),
            state
                .config
                .orchestrator
                .model
                .as_deref()
                .unwrap_or("default"),
            state.config.sign_in,
            state.config.max_workers,
            state.config.token_budget
        );
        buf.set_stringn(
            area.x + 1,
            y + 1,
            &orch,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(p.slate),
        );
    }

    if state.typing_gemini_key {
        let masked = "•".repeat(state.gemini_key_len);
        let prompt = format!("Enter Gemini API key (hidden, Enter save, Esc cancel): {masked}_");
        buf.set_stringn(
            area.x + 1,
            area.bottom() - 1,
            &prompt,
            usize::from(area.width.saturating_sub(2)),
            Style::default()
                .bg(p.bg_header)
                .fg(p.cyan)
                .add_modifier(Modifier::BOLD),
        );
    } else if let Some(target) = state.confirm_pending {
        let warn = format!(
            "⚠ Type CONFIRM to enable/run {target}: {}_",
            clean(state.confirm_input)
        );
        buf.set_stringn(
            area.x + 1,
            area.bottom() - 1,
            &warn,
            usize::from(area.width.saturating_sub(2)),
            Style::default()
                .bg(p.bg_header)
                .fg(p.crimson)
                .add_modifier(Modifier::BOLD),
        );
    } else if let Some(note) = state.notice {
        buf.set_stringn(
            area.x + 1,
            area.bottom() - 1,
            clean(note),
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_panel).fg(p.cyan),
        );
    }
}

fn on_off(val: bool) -> String {
    if val { "[ON]".into() } else { "[OFF]".into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foundry::tui::theme::ThemeName;

    #[test]
    fn settings_renders_save_update_quit_rows_even_when_scrolled() {
        let cfg = FactoryConfig::default();
        let palette = ThemeName::Foundry.palette();
        let state = SettingsTabState {
            config: &cfg,
            auto_merge_unconfirmed: false,
            theme: ThemeName::Foundry,
            show_bubbles: true,
            show_trails: true,
            show_packets: true,
            auto_assign: true,
            selected: 15,
            confirm_pending: None,
            confirm_input: "",
            repo_input: "",
            adding_repo: false,
            typing_gemini_key: false,
            gemini_key_len: 0,
            gemini_key_status: "no key",
            agy_status: "ready",
            notice: None,
            palette: &palette,
        };
        let area = Rect::new(0, 0, 90, 12);
        let mut buf = Buffer::empty(area);
        let mut hits = HitMap::default();
        render_settings_tab(area, &mut buf, &state, &mut hits);
        let text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("[SAVE]"), "{text}");
        assert!(text.contains("[UPDATE (CONFIRM)]"), "{text}");
        assert!(text.contains("[QUIT]"), "{text}");
    }
}
