mod common;

use std::fs;
use std::sync::Arc;

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::coordination::store::CoordStore;
use tandem::planning_view::PlanningApp;
use tandem::planning_view::data::{
    PlanningTab, append_review_comment, load_workspace, parse_review_comments, save_comment,
    valid_planning_doc_id,
};
use tandem::sidebar::app::SidebarApp;
use tandem::sidebar::model::SidebarRow;
use tandem::tmux::client::{Result as TmuxResult, TmuxClient, TmuxRunner};

struct MockTmux;

impl TmuxRunner for MockTmux {
    fn run(&self, argv: &[String]) -> TmuxResult {
        let joined = argv.join(" ");
        let out = if joined.contains("list-windows") {
            "main\t0\n".to_string()
        } else if joined.contains("new-window") {
            "%9\n".to_string()
        } else {
            String::new()
        };
        TmuxResult {
            code: 0,
            out,
            err: String::new(),
        }
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn screen_text(buf: &Buffer) -> String {
    (buf.area.y..buf.area.bottom())
        .map(|y| {
            (buf.area.x..buf.area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn seed_workspace(root: &std::path::Path) {
    fs::create_dir_all(root.join("sprints/s-001-demo")).unwrap();
    fs::write(
        root.join("sprints/s-001-demo/sprint.md"),
        "# Sprint s-001: Demo Sprint\n\n- **Status:** active\n- **Start:** 2026-12-20\n- **End:** 2027-01-03\n\n## Tasks\n\n| Phase | MoSCoW |\n|---|---|\n| p-001-demo | Must Have |\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("specs/p-001-demo")).unwrap();
    fs::write(
        root.join("specs/p-001-demo/impl.md"),
        "# Phase p-001: Demo Phase\n\n## Branch Strategy\n- branch: feature/demo\n\n## Repository Scope\n- repo: demo\n\n## Code Structure Diagram\nn/a\n\n## Timeline\n- t-001: Pending\n\n## Tasks\n- [ ] `t-001` — Build feature\n",
    )
    .unwrap();
    fs::write(
        root.join("specs/p-001-demo/t-001.md"),
        "# t-001: Build feature\n\n## Status\nPending\n\n## Objectives\n- [ ] Implement API\n",
    )
    .unwrap();
}

#[test]
fn sidebar_has_separator_and_planning_button_below_pull_requests() {
    let temp = TempDir::new();
    let store = CoordStore::new(temp.path().join("coord"));
    let tmux = TmuxClient::with_runner("tandem-test", None, Arc::new(MockTmux));
    let mut app = SidebarApp::new(temp.path().to_path_buf(), store, Some(tmux));

    let sep = app
        .rows
        .iter()
        .position(|r| *r == SidebarRow::Separator)
        .unwrap();
    let prs = app
        .rows
        .iter()
        .position(|r| *r == SidebarRow::PullRequests)
        .unwrap();
    let plan = app
        .rows
        .iter()
        .position(|r| *r == SidebarRow::Planning)
        .unwrap();
    assert!(!SidebarRow::Separator.is_selectable());
    assert_eq!(prs, sep + 1);
    assert_eq!(plan, prs + 1);

    let mut term = Terminal::new(TestBackend::new(28, 12)).unwrap();
    term.draw(|f| app.render(f.area(), f.buffer_mut())).unwrap();
    let text = screen_text(term.backend().buffer());
    assert!(text.contains("───"));
    assert!(text.contains("⇅ Pull Requests"));
    assert!(text.contains("▤ Specs & Sprints"));

    app.handle_key(&key(KeyCode::End));
    assert_eq!(app.selected, plan);
    app.handle_key(&key(KeyCode::Enter));
    assert!(app.status_msg.is_none());
}

#[test]
fn planning_view_browses_sprints_specs_tasks_and_saves_comments() {
    let temp = TempDir::new();
    seed_workspace(temp.path());

    let mut app = PlanningApp::new(temp.path().to_path_buf());
    assert_eq!(app.tab, PlanningTab::Sprints);
    assert_eq!(app.snapshot.sprints.len(), 1);
    assert_eq!(app.snapshot.specs.len(), 1);
    assert_eq!(app.snapshot.tasks.len(), 1);

    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.render(f.area(), f.buffer_mut())).unwrap();
    let screen = screen_text(term.backend().buffer());
    assert!(
        screen.contains("Specs, Tasks & Sprints [files]"),
        "{screen}"
    );
    assert!(screen.contains("Demo Sprint"), "{screen}");

    app.handle_key(&key(KeyCode::Char('2')));
    assert_eq!(app.tab, PlanningTab::Specs);
    app.handle_key(&key(KeyCode::Char('3')));
    assert_eq!(app.tab, PlanningTab::Tasks);
    assert!(app.current_item().unwrap().title.contains("Build feature"));

    app.handle_key(&key(KeyCode::Char('c')));
    assert!(app.commenting);
    for ch in "Add retry backoff for q123".chars() {
        app.handle_key(&key(KeyCode::Char(ch)));
    }
    assert!(!app.should_quit());
    assert_eq!(app.tab, PlanningTab::Tasks);
    app.handle_key(&key(KeyCode::Enter));
    assert!(!app.commenting);

    let reloaded = load_workspace(temp.path()).unwrap();
    assert_eq!(reloaded.tasks[0].comments.len(), 1);
    assert!(reloaded.tasks[0].comments[0].contains("Add retry backoff for q123"));

    let disk = fs::read_to_string(temp.path().join("specs/p-001-demo/t-001.md")).unwrap();
    assert!(disk.contains("## Review Comments"));
    assert!(disk.contains("Add retry backoff for q123"));

    term.draw(|f| app.render(f.area(), f.buffer_mut())).unwrap();
    assert!(screen_text(term.backend().buffer()).contains("Review Comments (1)"));

    let tab_hit = app.tab_hits[0].0;
    app.handle_mouse(&MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tab_hit.x,
        row: tab_hit.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.tab, PlanningTab::Sprints);

    app.handle_key(&key(KeyCode::Char('q')));
    assert!(app.should_quit());
}

#[test]
fn review_comment_validation_and_append_are_safe() {
    assert!(valid_planning_doc_id("specs/p-001-demo/impl.md"));
    assert!(valid_planning_doc_id("sprints/s-001-demo/sprint.md"));
    assert!(!valid_planning_doc_id("../secret.md"));
    assert!(!valid_planning_doc_id("specs/../evil.md"));
    assert!(!valid_planning_doc_id("/etc/passwd"));
    assert!(!valid_planning_doc_id("README.md"));

    assert!(append_review_comment("# Title\n", "   ", "2026-12-27 21:20").is_err());
    let first = append_review_comment("# Title\n\nBody\n", "First note\nline2", "2026-12-27 21:20")
        .unwrap();
    let second = append_review_comment(&first, "Second note", "2026-12-27 21:21").unwrap();
    let comments = parse_review_comments(&second);
    assert_eq!(comments.len(), 2);
    assert!(comments[0].contains("First note line2"));
    assert!(comments[1].contains("Second note"));

    let temp = TempDir::new();
    assert!(save_comment(temp.path(), "../escape.md", "hi").is_err());
}

fn open_app(root: &std::path::Path) -> PlanningApp {
    seed_workspace(root);
    let mut app = PlanningApp::new(root.to_path_buf());
    app.handle_key(&key(KeyCode::Char('3')));
    app
}

fn draw(app: &mut PlanningApp, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    screen_text(&buf)
}

fn ctrl_s() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
}

#[test]
fn enter_opens_a_document_that_can_be_edited_and_commented_on() {
    let dir = TempDir::new();
    let mut app = open_app(dir.path());
    let file = dir.path().join(&app.current_item().unwrap().doc_id);
    let before = std::fs::read_to_string(&file).unwrap();

    app.handle_key(&key(KeyCode::Enter));
    assert!(draw(&mut app, 100, 30).contains("e edit"));
    app.handle_key(&key(KeyCode::Char('e')));
    app.handle_paste("EDITED ");
    app.handle_key(&ctrl_s());
    let edited = format!("EDITED {before}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), edited);
    assert_eq!(app.current_item().unwrap().body, edited);

    app.handle_key(&key(KeyCode::Char('c')));
    app.handle_paste("from the window");
    app.handle_key(&ctrl_s());
    let commented = std::fs::read_to_string(&file).unwrap();
    assert!(commented.contains("(user, open): from the window"));

    app.handle_key(&key(KeyCode::Esc));
    assert!(app.reader.is_none() && !app.should_quit());
}

#[test]
fn a_stale_save_keeps_the_draft_and_the_newer_file() {
    let dir = TempDir::new();
    let mut app = open_app(dir.path());
    let file = dir.path().join(&app.current_item().unwrap().doc_id);
    app.handle_key(&key(KeyCode::Enter));
    app.handle_key(&key(KeyCode::Char('e')));
    app.handle_paste("DRAFT ");
    std::fs::write(&file, "newer\n").unwrap();
    app.handle_key(&ctrl_s());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "newer\n");
    let shown = draw(&mut app, 100, 30);
    assert!(shown.contains("DRAFT") && shown.contains("Not saved"));
}

#[test]
fn the_detail_pane_wraps_and_stops_at_its_end() {
    let dir = TempDir::new();
    let mut app = open_app(dir.path());
    let file = dir.path().join(&app.current_item().unwrap().doc_id);
    std::fs::write(
        &file,
        format!("# t-001: Long\n\n{}LASTWORD\n", "word ".repeat(60)),
    )
    .unwrap();
    app.reload();
    assert!(draw(&mut app, 100, 30).contains("LASTWORD"));
    for _ in 0..50 {
        app.handle_key(&key(KeyCode::PageDown));
    }
    assert!(draw(&mut app, 100, 12).contains("LASTWORD"));
}
