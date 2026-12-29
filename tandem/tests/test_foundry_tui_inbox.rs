#![cfg(unix)]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use tandem::factory::redact::RedactContext;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::store::models::{
    Actor, ActorKind, IdeaComment, IdeaRecord, IdeaStatus, Record,
};
use tandem::foundry::tui::app::Snapshot;
use tandem::foundry::tui::dashboard::{DashboardEffect, FoundryDashboard};
use tandem::foundry::tui::topbar::FoundryTab;
use tandem::foundry::tui::views::inbox::IdeaFilter;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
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

fn sample_idea(id: &str, title: &str, status: IdeaStatus) -> IdeaRecord {
    IdeaRecord {
        id: id.into(),
        title: title.into(),
        text: format!("Body for {title}"),
        status,
        feasibility_path: None,
        verdict: Some("Feasible".into()),
        effort: Some("S".into()),
        risks: vec!["Minor".into()],
        options: vec!["Option A".into()],
        chosen_option: None,
        spec: None,
        sprint: None,
        task_ids: Vec::new(),
        comments: Vec::new(),
        actor: Actor {
            kind: ActorKind::User,
            id: "user".into(),
        },
        created_at: 1.0,
    }
}

#[test]
fn legacy_idea_record_without_comments_deserializes_and_scrubs() {
    let raw = json!({
        "title": "Old idea",
        "text": "Still works",
        "status": "INBOX",
        "feasibility_path": null,
        "verdict": null,
        "options": [],
        "chosen_option": null,
        "spec": null,
        "actor": { "kind": "user", "id": "me" },
        "created_at": 1.0
    });
    let mut idea: IdeaRecord = serde_json::from_value(raw).expect("backward compatible");
    assert!(idea.comments.is_empty());

    idea.comments.push(IdeaComment {
        id: "cmt-1".into(),
        author: Actor {
            kind: ActorKind::User,
            id: "user".into(),
        },
        text: "note sk-ant-api03-SECRETCOMMENTTOKEN1234567890abcdef".into(),
        created_at: 2.0,
    });
    idea.scrub(&RedactContext::default());
    assert!(!idea.comments[0].text.contains("SECRETCOMMENTTOKEN"));
}

#[test]
fn inbox_menu_crud_comment_retry_and_confirm_delete() {
    let mut snap = Snapshot::default();
    snap.ideas.insert(
        "idea-3".into(),
        sample_idea("idea-3", "Add status.py", IdeaStatus::Inbox),
    );
    snap.ideas.insert(
        "idea-1".into(),
        sample_idea("idea-1", "Old rejected", IdeaStatus::Rejected),
    );

    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap);
    dash.toggle_menu_modal();
    let area = Rect::new(0, 0, 140, 40);
    let mut mbuf = Buffer::empty(area);
    dash.render(area, &mut mbuf);
    let mscreen = buffer_text(&mbuf);
    assert!(mscreen.contains("[I] INBOX"), "{mscreen}");
    assert!(mscreen.contains("(1)"), "{mscreen}");

    dash.handle_key(key(KeyCode::Char('i')));
    assert_eq!(dash.active_tab, FoundryTab::Inbox);

    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    let screen = buffer_text(&buf);
    assert!(screen.contains("I#3"), "{screen}");
    assert!(screen.contains("Add status.py"), "{screen}");
    assert!(screen.contains("[+ NEW (n)]"), "{screen}");
    assert!(screen.contains("[RETRY (r)]"), "{screen}");

    assert_eq!(
        dash.handle_key(key(KeyCode::Char('r'))),
        DashboardEffect::RetryIdea {
            id: "idea-3".into()
        }
    );

    dash.handle_key(key(KeyCode::Char('n')));
    type_str(&mut dash, "New idea title");
    dash.handle_key(key(KeyCode::Enter));
    type_str(&mut dash, "Detailed description");
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::CreateIdea {
            title: "New idea title".into(),
            text: "Detailed description".into(),
        }
    );

    dash.handle_key(key(KeyCode::Char('e')));
    dash.handle_key(key(KeyCode::Enter));
    type_str(&mut dash, "!");
    assert!(matches!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::UpdateIdea { ref id, .. } if id == "idea-3"
    ));

    dash.handle_key(key(KeyCode::Char('c')));
    type_str(&mut dash, "Needs feasibility check");
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::CommentIdea {
            id: "idea-3".into(),
            text: "Needs feasibility check".into(),
        }
    );

    assert_eq!(
        dash.handle_key(key(KeyCode::Char('d'))),
        DashboardEffect::None
    );
    assert_eq!(dash.confirm_pending, Some("delete_idea"));
    type_str(&mut dash, "wrong");
    assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::None);
    for _ in 0..5 {
        dash.handle_key(key(KeyCode::Backspace));
    }
    type_str(&mut dash, "CONFIRM");
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::DeleteIdea {
            id: "idea-3".into()
        }
    );

    dash.handle_key(key(KeyCode::Char('f')));
    assert_eq!(dash.idea_filter, IdeaFilter::Inbox);
}

#[test]
fn inbox_pins_target_across_new_idea_blocks_mouse_during_confirm_and_ignores_chords() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut snap = Snapshot::default();
    snap.ideas.insert(
        "idea-3".into(),
        sample_idea("idea-3", "Pinned target", IdeaStatus::Inbox),
    );
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap);
    dash.handle_key(key(KeyCode::Char('i')));

    dash.handle_key(key(KeyCode::Char('c')));
    dash.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    dash.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    type_str(&mut dash, "Keep pinned");
    dash.snapshot.ideas.insert(
        "idea-4".into(),
        sample_idea("idea-4", "Arrived later", IdeaStatus::Inbox),
    );
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::CommentIdea {
            id: "idea-3".into(),
            text: "Keep pinned".into(),
        }
    );

    dash.list_index = 1;
    dash.handle_key(key(KeyCode::Char('d')));
    assert_eq!(dash.confirm_target_id.as_deref(), Some("idea-3"));
    let area = Rect::new(0, 0, 140, 40);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    assert_eq!(
        dash.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }),
        DashboardEffect::None
    );
    assert_eq!(dash.confirm_pending, Some("delete_idea"));
    dash.snapshot.ideas.insert(
        "idea-5".into(),
        sample_idea("idea-5", "Newest idea", IdeaStatus::Inbox),
    );
    type_str(&mut dash, "CONFIRM");
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::DeleteIdea {
            id: "idea-3".into()
        }
    );
}

#[test]
fn inbox_menu_syncs_selection_clears_when_empty_and_keeps_retry_visible() {
    let mut snap = Snapshot::default();
    let mut big = sample_idea("idea-3", "Long idea", IdeaStatus::Inbox);
    big.text = "Long paragraph ".repeat(40);
    for i in 0..8 {
        big.comments.push(IdeaComment {
            id: format!("cmt-{i}"),
            author: Actor {
                kind: ActorKind::User,
                id: "user".into(),
            },
            text: format!("Comment line {i}"),
            created_at: i as f64,
        });
    }
    snap.ideas.insert("idea-3".into(), big);

    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap);
    dash.set_tab(FoundryTab::Inbox);
    assert_eq!(
        dash.selected,
        tandem::foundry::tui::right_column::InspectorTarget::Idea("idea-3".into())
    );

    let area = Rect::new(0, 0, 140, 28);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    let screen = buffer_text(&buf);
    assert!(screen.contains("[RETRY ASSESSMENT]"), "{screen}");

    dash.snapshot.ideas.clear();
    dash.set_tab(FoundryTab::Inbox);
    assert!(
        !matches!(
            dash.selected,
            tandem::foundry::tui::right_column::InspectorTarget::Idea(_)
        ),
        "stale idea selection should clear when inbox is empty"
    );
}
