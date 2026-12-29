#![cfg(unix)]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::factory::redact::RedactContext;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::tui::chat_pane::SlashCommand;
use tandem::foundry::tui::command_pane::{
    CommandPane, CommandSubmit, MAX_CMD_CHARS, MAX_CMD_HISTORY,
};
use tandem::foundry::tui::dashboard::{DashboardEffect, FocusZone, FoundryDashboard};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn type_str(dash: &mut FoundryDashboard, text: &str) {
    for ch in text.chars() {
        dash.handle_key(key(KeyCode::Char(ch)));
    }
}

fn buffer_text(buf: &Buffer) -> String {
    (buf.area.y..buf.area.bottom())
        .map(|y| {
            (buf.area.x..buf.area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn command_pane_parses_help_retry_errors_and_sanitizes() {
    let ctx = RedactContext::default();
    let mut pane = CommandPane::default();
    assert_eq!(pane.submit(&ctx), CommandSubmit::Empty);

    for ch in "/help".chars() {
        pane.push_char(ch);
    }
    assert_eq!(pane.submit(&ctx), CommandSubmit::Help);

    for ch in "/retry I#3".chars() {
        pane.push_char(ch);
    }
    assert!(matches!(
        pane.submit(&ctx),
        CommandSubmit::Parsed {
            command: SlashCommand::Retry(ref id),
            ..
        } if id == "I#3"
    ));

    for ch in "/bogus".chars() {
        pane.push_char(ch);
    }
    assert!(matches!(pane.submit(&ctx), CommandSubmit::Error { .. }));

    pane.push_char('\x1b');
    pane.push_char('\u{0007}');
    assert!(pane.input().is_empty());

    for _ in 0..(MAX_CMD_CHARS + 50) {
        pane.push_char('a');
    }
    assert_eq!(pane.input().chars().count(), MAX_CMD_CHARS);
}

#[test]
fn command_pane_history_is_bounded_and_redacts_secrets() {
    let ctx = RedactContext::default();
    let mut pane = CommandPane::default();
    let secret = "sk-ant-api03-SECRETCOMMANDTOKEN1234567890abcdef";
    for i in 0..(MAX_CMD_HISTORY + 10) {
        for ch in format!("/idea item {i} {secret}").chars() {
            pane.push_char(ch);
        }
        let _ = pane.submit(&ctx);
    }
    assert_eq!(pane.history().len(), MAX_CMD_HISTORY);
    for entry in pane.history() {
        assert!(!entry.contains("SECRETCOMMANDTOKEN"), "{entry}");
    }
    pane.history_prev();
    assert!(pane.input().contains("item 59"));
    pane.history_next();
    assert!(pane.input().is_empty());
}

#[test]
fn dashboard_command_pane_focus_rendering_click_and_ctrl_g() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    let area = Rect::new(0, 0, 120, 32);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    let screen = buffer_text(&buf);
    assert!(screen.contains("COMMAND"), "{screen}");
    assert!(screen.contains("/help"), "{screen}");

    let cmd_row = screen
        .lines()
        .position(|l| l.contains("COMMAND"))
        .expect("COMMAND row");
    dash.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: cmd_row as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(dash.focus, FocusZone::Command);

    assert_eq!(dash.handle_key(ctrl('g')), DashboardEffect::None);
    assert_eq!(dash.focus, FocusZone::Command);

    dash.handle_key(key(KeyCode::Esc));
    assert_eq!(dash.focus, FocusZone::Viewport);

    assert_eq!(
        dash.handle_key(key(KeyCode::Char('/'))),
        DashboardEffect::None
    );
    assert_eq!(dash.focus, FocusZone::Command);
    type_str(&mut dash, "retry I#3");
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::RunCommand("/retry I#3".to_string())
    );

    dash.handle_key(ctrl('u'));
    dash.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
    assert!(dash.command_pane.input().is_empty());

    dash.command_pane.begin_command();
    dash.command_pane.begin_command();
    assert!(dash.command_pane.is_running());
    dash.command_pane.end_command();
    assert!(dash.command_pane.is_running());
    dash.command_pane.end_command();
    assert!(!dash.command_pane.is_running());
    dash.command_pane.end_command();
    assert!(!dash.command_pane.is_running());
}

#[test]
fn a_command_that_does_not_parse_shows_under_any_repo_scope() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.repo_scope = "proving-grounds".to_string();
    dash.focus = FocusZone::Command;
    type_str(&mut dash, "/bogus");
    dash.handle_key(key(KeyCode::Enter));
    let shown = dash.logs.visible(&dash.repo_scope);
    assert!(
        shown.iter().any(|entry| entry.message.contains("/bogus")),
        "{shown:?}"
    );
}
