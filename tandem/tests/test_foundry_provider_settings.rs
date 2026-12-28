//! Tests for Gemini provider settings in the redesigned Foundry dashboard.
#![cfg(unix)]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use tandem::foundry::config::FactoryConfig;
use tandem::foundry::runner::agy::AgyPermissions;
use tandem::foundry::tui::dashboard::{DashboardEffect, FoundryDashboard};
use tandem::foundry::tui::topbar::FoundryTab;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn buffer_text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn provider_rows_default_off_and_hide_typed_gemini_key() {
    let cfg = FactoryConfig::default();
    assert!(!cfg.gemini_sdk_enabled);
    assert!(!cfg.agy_enabled);
    assert_eq!(cfg.agy_permissions, AgyPermissions::Sandboxed);

    let mut dash = FoundryDashboard::new(cfg, false);
    dash.set_tab(FoundryTab::Settings);
    dash.list_index = 10;

    assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::None);
    assert!(dash.typing_gemini_key);

    let secret = "AIzaSyFAKEKEYVALUE00001234";
    for ch in secret.chars() {
        assert_eq!(
            dash.handle_key(key(KeyCode::Char(ch))),
            DashboardEffect::None
        );
    }

    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    let screen = buffer_text(&buf);
    assert!(!screen.contains(secret), "secret key must never render");
    assert!(screen.contains("••••"), "hidden bullets should render");
    assert!(screen.contains("Gemini: SDK API key (1st)"));
    assert!(screen.contains("Gemini: agy (2nd)"));
    assert!(screen.contains("(paid)"));

    let effect = dash.handle_key(key(KeyCode::Enter));
    assert_eq!(effect, DashboardEffect::SaveGeminiKey(secret.into()));
    assert!(!dash.typing_gemini_key);
    assert!(dash.gemini_key_input.is_empty());

    assert_eq!(
        dash.handle_key(key(KeyCode::Delete)),
        DashboardEffect::ClearGeminiKey
    );
}

#[test]
fn agy_toggle_and_confirm_gated_permissions() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.set_tab(FoundryTab::Settings);

    dash.list_index = 11;
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::ToggleAgyProvider(true)
    );
    assert!(dash.config.agy_enabled);

    dash.list_index = 12;
    assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::None);
    assert_eq!(dash.confirm_pending, Some("agy_permissions_auto"));
    for ch in "CONFIRM".chars() {
        dash.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::ConfirmSetting {
            target: "agy_permissions_auto"
        }
    );
}

#[test]
fn config_persists_provider_toggles_without_keys() {
    let parsed = FactoryConfig::parse("gemini_sdk_enabled = true\nagy_enabled = true\n").unwrap();
    assert!(parsed.gemini_sdk_enabled);
    assert!(parsed.agy_enabled);
    let tmp = std::env::temp_dir().join(format!("prov_settings_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let refused = FactoryConfig::set(&tmp, "gemini_sdk_enabled", "AIzaFakeKey123456");
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(refused.is_err());
}
