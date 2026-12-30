//! Opening, commenting on and editing one text from the Foundry dashboard.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::store::Table;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::tui::app::{Progress, Snapshot};
use tandem::foundry::tui::dashboard::{DashboardEffect, FocusZone, FoundryDashboard};
use tandem::foundry::tui::right_column::InspectorTarget;
use tandem::foundry::tui::topbar::FoundryTab;
use tandem::planning_view::texts::{SaveOutcome, TextTarget};
use tandem::ui::reader::{Editable, ReaderDoc};

const AREA: Rect = Rect::new(0, 0, 140, 44);

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn screen(dash: &mut FoundryDashboard) -> Vec<String> {
    let mut buf = Buffer::empty(AREA);
    dash.render(AREA, &mut buf);
    (0..AREA.height)
        .map(|y| (0..AREA.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn click(dash: &mut FoundryDashboard, needle: &str) -> DashboardEffect {
    let rows = screen(dash);
    let (row, column) = rows
        .iter()
        .enumerate()
        .find_map(|(y, r)| r.find(needle).map(|at| (y, r[..at].chars().count())))
        .unwrap_or_else(|| panic!("{needle:?} is not on screen"));
    dash.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    })
}

fn task(id: &str, spec: &str, repo: &str) -> TaskRecord {
    let task: TaskRecord = serde_json::from_value(json!({
        "spec": spec, "sprint": null, "code": id, "title": format!("Title {id}"),
        "file_path": null, "content_hash": null, "owned_paths": [], "depends_on": [],
        "verify_cmd": null, "status": "QUEUED", "objectives_done": 0, "objectives_total": 0,
        "progress_pct": 0.0, "worktree_path": null, "branch_name": null, "retry_count": 0,
        "review_rounds": 0, "repo_id": repo
    }))
    .unwrap();
    TaskRecord {
        id: id.into(),
        ..task
    }
}

fn idea(id: &str) -> IdeaRecord {
    let idea: IdeaRecord = serde_json::from_value(json!({
        "title": format!("Title {id}"), "text": "text", "status": "INBOX",
        "feasibility_path": null, "verdict": null, "options": [], "chosen_option": null,
        "spec": null, "actor": { "kind": "user", "id": "ana" }, "created_at": 1.0
    }))
    .unwrap();
    IdeaRecord {
        id: id.into(),
        ..idea
    }
}

fn dash() -> FoundryDashboard {
    let mut snap = Snapshot::default();
    for i in 1..=60 {
        for (table, prefix) in [(Table::Spec, "p"), (Table::Sprint, "s")] {
            let progress = Progress {
                status: "open".into(),
                percent: 10.0,
            };
            snap.progress
                .insert((table, format!("{prefix}-{i:03}")), progress);
        }
        let id = format!("t-{i:03}");
        let repo = if i % 2 == 0 { "web" } else { "api" };
        snap.tasks
            .insert(id.clone(), task(&id, &format!("p-{i:03}"), repo));
        let id = format!("idea-{i}");
        snap.ideas.insert(id.clone(), idea(&id));
    }
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), true);
    dash.load(snap);
    dash
}

fn doc(body: &str) -> ReaderDoc {
    ReaderDoc {
        heading: "TASK t-001 · rev 1".into(),
        title: String::new(),
        body: body.into(),
        comments: Vec::new(),
        editable: Editable::Body,
        no_comments: None,
        save_warning: None,
        version: "1".into(),
    }
}

fn opened(body: &str) -> FoundryDashboard {
    let mut dash = dash();
    dash.set_tab(FoundryTab::Tasks);
    let DashboardEffect::OpenText(target) = dash.handle_key(key(KeyCode::Enter)) else {
        panic!("not opened");
    };
    dash.text_opened(target, Ok(doc(body)));
    dash
}

#[test]
fn enter_opens_the_selected_row_of_all_four_tabs() {
    for (tab, target) in [
        (FoundryTab::Inbox, TextTarget::Idea("idea-59".into())),
        (FoundryTab::Sprints, TextTarget::Sprint("s-002".into())),
        (FoundryTab::Specs, TextTarget::Spec("p-002".into())),
        (FoundryTab::Tasks, TextTarget::Task("t-002".into())),
    ] {
        let mut dash = dash();
        dash.set_tab(tab);
        dash.handle_key(key(KeyCode::Down));
        assert_eq!(
            dash.handle_key(key(KeyCode::Enter)),
            DashboardEffect::OpenText(target)
        );
    }
}

#[test]
fn lists_scroll_to_the_selection_and_stop_at_the_last_row() {
    for (tab, last) in [
        (FoundryTab::Inbox, "Title idea-1 "),
        (FoundryTab::Sprints, "s-060"),
        (FoundryTab::Specs, "p-060"),
        (FoundryTab::Tasks, "t-060"),
    ] {
        let mut dash = dash();
        dash.set_tab(tab);
        assert!(!screen(&mut dash).join("\n").contains(last), "{last}");
        for _ in 0..100 {
            dash.handle_key(key(KeyCode::Down));
        }
        assert_eq!(dash.list_index, 59);
        assert!(screen(&mut dash).join("\n").contains(last), "{last}");
        dash.handle_key(key(KeyCode::Up));
        assert_eq!(dash.list_index, 58);
    }
}

#[test]
fn a_click_selects_a_row_and_a_click_on_the_selected_row_opens_it() {
    let mut dash = dash();
    dash.set_tab(FoundryTab::Specs);
    assert!(matches!(
        click(&mut dash, "p-003"),
        DashboardEffect::PersistTuiState(_)
    ));
    assert_eq!(dash.selected, InspectorTarget::Spec("p-003".into()));
    screen(&mut dash);
    assert_eq!(
        click(&mut dash, "p-003"),
        DashboardEffect::OpenText(TextTarget::Spec("p-003".into()))
    );
}

#[test]
fn a_repo_scope_opens_the_spec_that_is_shown() {
    let mut dash = dash();
    dash.repo_scope = "web".into();
    dash.set_tab(FoundryTab::Specs);
    dash.handle_key(key(KeyCode::Down));
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::OpenText(TextTarget::Spec("p-004".into()))
    );
}

#[test]
fn a_task_changes_status_only_with_its_key_or_button() {
    let mut dash = dash();
    dash.set_tab(FoundryTab::Tasks);
    let cycled = |effect| matches!(effect, DashboardEffect::CycleTaskStatus { .. });
    assert!(!cycled(dash.handle_key(key(KeyCode::Enter))));
    assert!(cycled(dash.handle_key(key(KeyCode::Char('c')))));
    assert!(cycled(click(&mut dash, "[CYCLE]")));
}

#[test]
fn an_empty_tab_opens_nothing() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), true);
    for tab in [
        FoundryTab::Inbox,
        FoundryTab::Sprints,
        FoundryTab::Specs,
        FoundryTab::Tasks,
    ] {
        dash.set_tab(tab);
        assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::None);
    }
}

#[test]
fn the_window_takes_every_key_until_it_is_closed() {
    let mut dash = opened("the text");
    assert!(screen(&mut dash).join("\n").contains("the text"));
    dash.handle_key(key(KeyCode::Char('4')));
    assert_eq!(dash.active_tab, FoundryTab::Tasks);
    assert_eq!(dash.handle_key(ctrl('c')), DashboardEffect::None);
    assert!(dash.reader.is_none() && !dash.should_quit);
}

#[test]
fn a_comment_and_an_edit_are_handed_on_with_their_target() {
    let target = TextTarget::Task("t-001".into());
    let mut dash = opened("body");
    dash.handle_key(key(KeyCode::Char('c')));
    dash.handle_paste("look");
    assert_eq!(
        dash.handle_key(ctrl('s')),
        DashboardEffect::CommentText {
            target: target.clone(),
            text: "look".into()
        }
    );
    dash.text_commented(Ok(Ok(doc("body\nlook"))));
    assert!(screen(&mut dash).join("\n").contains("Comment saved."));

    dash.handle_key(key(KeyCode::Char('e')));
    dash.handle_paste("new ");
    let effect = dash.handle_key(ctrl('s'));
    assert!(!format!("{effect:?}").contains("new body"));
    assert_eq!(
        effect,
        DashboardEffect::SaveText {
            target,
            title: String::new(),
            body: "new body\nlook".into(),
            version: "1".into()
        }
    );
    dash.text_saved(Ok(SaveOutcome::Saved(doc("new body\nlook"))));
    assert!(screen(&mut dash).join("\n").contains("Saved."));
}

#[test]
fn live_updates_and_failed_saves_leave_the_draft() {
    let mut dash = opened("body");
    dash.handle_key(key(KeyCode::Char('e')));
    dash.handle_paste("draft ");
    assert!(dash.is_text_input_active());
    dash.apply_event(FoundryEvent::TaskUpdated(task("t-001", "p-001", "api")));
    dash.apply_event(FoundryEvent::Removed {
        table: Table::Task,
        id: "t-001".into(),
    });
    dash.apply_event(FoundryEvent::TuiStateUpdated(FoundryTuiState {
        active_tab: "prs".into(),
        ..FoundryTuiState::default()
    }));
    dash.text_saved(Err("the store is down".into()));
    let shown = screen(&mut dash).join("\n");
    assert!(shown.contains("draft body") && shown.contains("the store is down"));
    dash.text_saved(Ok(SaveOutcome::Conflict(doc("theirs"))));
    assert!(screen(&mut dash).join("\n").contains("draft body"));
}

#[test]
fn a_text_that_cannot_be_opened_is_reported() {
    let mut dash = dash();
    dash.text_opened(TextTarget::Spec("p-001".into()), Err("gone".into()));
    assert!(dash.reader.is_none());
    assert!(dash.notice.as_deref().unwrap().contains("gone"));
}

#[test]
fn a_paste_types_into_the_open_input_and_is_never_a_shortcut() {
    let mut dash = dash();
    dash.set_tab(FoundryTab::Tasks);
    dash.handle_paste("quit");
    assert!(!dash.should_quit && dash.active_tab == FoundryTab::Tasks);

    dash.handle_key(key(KeyCode::Char('n')));
    dash.handle_paste("two\nlines\n");
    assert_eq!(dash.new_task_title, "two lines");
    assert!(dash.creating_task);
    dash.handle_key(key(KeyCode::Esc));

    dash.focus = FocusZone::Command;
    dash.handle_paste("/help");
    assert!(matches!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::RunCommand(_)
    ));
}
