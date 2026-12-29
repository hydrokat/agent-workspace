use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::tui::app::Snapshot;
use tandem::foundry::tui::dashboard::{DashboardEffect, FocusZone, FoundryDashboard};
use tandem::foundry::tui::right_column::InspectorTarget;
use tandem::foundry::tui::theme::ThemeName;
use tandem::foundry::tui::topbar::FoundryTab;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn click_text(dash: &mut FoundryDashboard, area: Rect, needle: &str) -> DashboardEffect {
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    for y in area.y..area.bottom() {
        let row: String = (area.x..area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect();
        if let Some(pos) = row.find(needle) {
            let col = area.x + row[..pos].chars().count() as u16;
            return dash.handle_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row: y,
                modifiers: KeyModifiers::NONE,
            });
        }
    }
    panic!("text {needle:?} not found on screen");
}

fn snap() -> Snapshot {
    let mut s = Snapshot::default();
    s.repos.insert(
        "api".into(),
        RepoRecord {
            id: "api".into(),
            name: "api".into(),
            path: "codebase-symlinks/api".into(),
            stack: "Rust".into(),
            branch: "main".into(),
            color: "#ffb000".into(),
            ci_status: "PASS".into(),
            is_symlink: true,
        },
    );
    s.repos.insert(
        "web".into(),
        RepoRecord {
            id: "web".into(),
            name: "web".into(),
            path: "codebase-symlinks/web".into(),
            stack: "TS".into(),
            branch: "main".into(),
            color: "#33e6ff".into(),
            ci_status: "PASS".into(),
            is_symlink: true,
        },
    );
    s.tasks.insert(
        "t-1".into(),
        TaskRecord {
            id: "t-1".into(),
            spec: Some("SPEC-1".into()),
            sprint: Some("S-1".into()),
            code: "t-1".into(),
            title: "Build endpoint".into(),
            file_path: None,
            content_hash: None,
            owned_paths: vec![],
            depends_on: vec![],
            verify_cmd: None,
            status: TaskStatus::Queued,
            objectives_done: 0,
            objectives_total: 1,
            progress_pct: 0.0,
            worktree_path: None,
            branch_name: None,
            retry_count: 0,
            review_rounds: 0,
            repo_id: Some("api".into()),
            room_id: Some("FORGE".into()),
            assignee: None,
        },
    );
    s
}

#[test]
fn mcp_live_events_update_dashboard_state_and_theme() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap());

    let ts = FoundryTuiState {
        id: FOUNDRY_TUI_STATE_ID.into(),
        active_tab: "TASKS".into(),
        repo_scope: "api".into(),
        selected_kind: Some("task".into()),
        selected_id: Some("t-1".into()),
        running: true,
        theme: "phosphor".into(),
        show_bubbles: false,
        show_trails: false,
        show_packets: true,
        auto_assign: false,
        focus_sprint: Some("S-1".into()),
        focus_spec: Some("SPEC-1".into()),
        focus_task: Some("t-1".into()),
        last_room_event: None,
    };
    dash.apply_event(FoundryEvent::TuiStateUpdated(ts));

    assert_eq!(dash.active_tab, FoundryTab::Tasks);
    assert_eq!(dash.repo_scope, "api");
    assert_eq!(dash.theme, ThemeName::Phosphor);
    assert!(!dash.show_bubbles && !dash.show_trails && dash.show_packets);
    assert_eq!(dash.selected, InspectorTarget::Task("t-1".into()));
}

#[test]
fn keyboard_and_mouse_mirror_actions_and_ctrl_g_passes_through() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap());
    let area = Rect::new(0, 0, 140, 40);

    assert_eq!(dash.handle_key(ctrl('g')), DashboardEffect::None);
    assert_eq!(dash.handle_key(key(KeyCode::Tab)), DashboardEffect::None);
    assert_eq!(dash.focus, FocusZone::Logs);
    assert_eq!(
        dash.handle_key(key(KeyCode::BackTab)),
        DashboardEffect::None
    );
    assert_eq!(dash.focus, FocusZone::Viewport);

    assert!(matches!(
        dash.handle_key(key(KeyCode::Char('5'))),
        DashboardEffect::PersistTuiState(_)
    ));
    assert_eq!(dash.active_tab, FoundryTab::Tasks);

    assert_eq!(click_text(&mut dash, area, "MENU"), DashboardEffect::None);
    assert!(matches!(
        click_text(&mut dash, area, "[3] SPRINTS"),
        DashboardEffect::PersistTuiState(_)
    ));
    assert_eq!(dash.active_tab, FoundryTab::Sprints);

    assert!(matches!(
        click_text(&mut dash, area, "[RUNNING]"),
        DashboardEffect::ToggleRunning(false)
    ));
    assert!(!dash.running);
    assert_eq!(
        dash.handle_key(key(KeyCode::Char(' '))),
        DashboardEffect::ToggleRunning(true)
    );
    assert!(dash.running);

    dash.handle_key(key(KeyCode::Char('r')));
    assert_eq!(dash.repo_scope, "api");
    click_text(&mut dash, area, "[REPO: api]");
    assert_eq!(dash.repo_scope, "web");
}

#[test]
fn text_inputs_capture_shortcuts_without_navigation_collisions() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap());
    dash.set_tab(FoundryTab::Tasks);

    dash.handle_key(key(KeyCode::Char('n')));
    assert!(dash.creating_task);
    for ch in ['q', '1', 'r', ' ', ',', 'x'] {
        dash.handle_key(key(KeyCode::Char(ch)));
    }
    assert!(!dash.should_quit);
    assert_eq!(dash.active_tab, FoundryTab::Tasks);
    assert_eq!(dash.repo_scope, "ALL");
    assert_eq!(dash.new_task_title, "q1r ,x");

    let effect = dash.handle_key(key(KeyCode::Enter));
    assert_eq!(
        effect,
        DashboardEffect::CreateTask {
            title: "q1r ,x".into(),
            repo_id: None,
            room_id: Some("FORGE".into()),
        }
    );
}

#[test]
fn settings_confirm_gate_requires_exact_word() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap());
    dash.set_tab(FoundryTab::Settings);
    dash.list_index = 5;
    dash.handle_key(key(KeyCode::Enter));
    assert_eq!(dash.confirm_pending, Some("auto_merge"));

    for ch in "confirm".chars() {
        dash.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::None);
    assert_eq!(dash.confirm_pending, Some("auto_merge"));

    for _ in 0..7 {
        dash.handle_key(key(KeyCode::Backspace));
    }
    for ch in "CONFIRM".chars() {
        dash.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::ConfirmSetting {
            target: "auto_merge"
        }
    );
}
