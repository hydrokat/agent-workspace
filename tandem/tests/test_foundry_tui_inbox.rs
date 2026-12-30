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

fn choosing(options: &[&str]) -> FoundryDashboard {
    let mut idea = sample_idea("idea-1", "Add --json", IdeaStatus::Assessed);
    idea.options = options.iter().map(|o| o.to_string()).collect();
    let mut snap = Snapshot::default();
    snap.ideas.insert("idea-1".into(), idea);
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snap);
    dash.handle_key(key(KeyCode::Char('i')));
    dash
}

fn drawn(dash: &mut FoundryDashboard, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    buffer_text(&buf)
}

#[test]
fn a_number_picks_a_direction_and_only_enter_confirms_it() {
    let mut dash = choosing(&["Extend main", "Use argparse", "Reject the idea"]);
    let screen = drawn(&mut dash, 140, 40);
    for expected in [
        "I#1 CHOOSE A DIRECTION",
        "[1] Extend main",
        "[2] Use argparse",
        "[3] Reject the idea",
    ] {
        assert!(screen.contains(expected), "{expected}: {screen}");
    }

    assert_eq!(
        dash.handle_key(key(KeyCode::Char('2'))),
        DashboardEffect::None
    );
    assert_eq!(dash.active_tab, FoundryTab::Inbox);
    assert!(dash.is_text_input_active());
    assert!(drawn(&mut dash, 140, 40).contains("Choose for I#1: Use argparse? Enter yes"));
    assert_eq!(dash.handle_key(key(KeyCode::Esc)), DashboardEffect::None);
    assert_eq!(dash.pending_choice, None);

    dash.handle_key(key(KeyCode::Char('2')));
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::ChooseIdea {
            id: "idea-1".into(),
            option: "Use argparse".into(),
        }
    );
    assert_eq!(dash.pending_choice, None);
}

#[test]
fn a_pick_keeps_its_option_and_is_dropped_when_it_leaves_the_screen() {
    let mut dash = choosing(&["First", "Second"]);
    dash.handle_key(key(KeyCode::Char('1')));
    dash.snapshot.ideas.get_mut("idea-1").unwrap().options = vec!["Swapped".into()];
    assert_eq!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::ChooseIdea {
            id: "idea-1".into(),
            option: "First".into(),
        }
    );

    let mut dash = choosing(&["First"]);
    dash.handle_key(key(KeyCode::Char('1')));
    dash.active_tab = FoundryTab::Specs;
    assert!(!matches!(
        dash.handle_key(key(KeyCode::Enter)),
        DashboardEffect::ChooseIdea { .. }
    ));
}

#[test]
fn clicking_an_option_picks_it_and_a_missing_number_does_not_leave_the_inbox() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut dash = choosing(&["Extend main", "Use argparse"]);
    let screen = drawn(&mut dash, 140, 40);
    let shown: Vec<(u16, u16)> = screen
        .lines()
        .enumerate()
        .flat_map(|(row, line)| {
            line.match_indices("[2] Use argparse")
                .map(|(at, _)| (line[..at].chars().count() as u16, row as u16))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(shown.len(), 2, "the list and the right column: {screen}");
    for (column, row) in shown {
        dash.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            dash.pending_choice,
            Some(("idea-1".into(), "Use argparse".into()))
        );
        dash.handle_key(key(KeyCode::Esc));
    }

    dash.handle_key(key(KeyCode::Char('7')));
    assert_eq!(dash.pending_choice, None);
    assert_eq!(dash.notice.as_deref(), Some("Pick an option from 1 to 2."));

    dash.snapshot.ideas.get_mut("idea-1").unwrap().status = IdeaStatus::Chosen;
    dash.handle_key(key(KeyCode::Char('4')));
    assert_eq!(dash.active_tab, FoundryTab::Specs);
}

#[test]
fn every_option_is_numbered_on_a_small_screen_and_secrets_are_hidden() {
    let long = "a long description of this direction ".repeat(6);
    let mut dash = choosing(&[
        &long,
        "note sk-ant-api03-SECRETOPTIONTOKEN1234567890abcdef",
        "Third",
        "Reject the idea",
    ]);
    let screen = drawn(&mut dash, 80, 24);
    for number in 1..=4 {
        assert!(screen.contains(&format!("[{number}] ")), "{screen}");
    }
    assert!(!screen.contains("SECRETOPTIONTOKEN"), "{screen}");
    for (width, height) in [(20, 8), (30, 12), (10, 4), (1, 1)] {
        drawn(&mut dash, width, height);
    }
}

#[test]
fn the_dashboard_says_where_to_choose_when_an_assessment_ends() {
    use tandem::foundry::store::live::FoundryEvent;
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.apply_event(FoundryEvent::IdeaUpdated(sample_idea(
        "idea-1",
        "Add --json",
        IdeaStatus::Assessing,
    )));
    assert_eq!(dash.notice, None);
    for _ in 0..2 {
        dash.apply_event(FoundryEvent::IdeaUpdated(sample_idea(
            "idea-1",
            "Add --json",
            IdeaStatus::Assessed,
        )));
    }
    let entries = dash.logs.visible("ALL");
    let asked = entries
        .iter()
        .filter(|e| e.message.contains("I#1: choose a direction. Press i"))
        .count();
    assert_eq!(asked, 1);
    assert_eq!(
        tandem::foundry::tui::views::inbox::inbox_badge_count(&dash.snapshot),
        1
    );
}

#[test]
fn choose_finds_the_idea_and_explains_what_is_wrong() {
    use tandem::foundry::tui::chat_pane::{SlashCommand, parse_command, resolve_choice};
    let pick = |idea: Option<&str>, option| {
        Ok(SlashCommand::Choose {
            idea: idea.map(str::to_string),
            option,
        })
    };
    assert_eq!(parse_command("/choose I#1 2"), pick(Some("I#1"), 2));
    assert_eq!(parse_command("/choose 2"), pick(None, 2));
    assert_eq!(parse_command("2"), pick(None, 2));
    for bad in [
        "/choose",
        "/choose I#1",
        "/choose I#1 2 3",
        "/choose 0",
        "0",
        "2 now",
    ] {
        assert!(parse_command(bad).is_err(), "{bad}");
    }

    let mut ideas = choosing(&["First", "Second"]).snapshot.ideas;
    let second = Ok(("idea-1".to_string(), "Second".to_string()));
    assert_eq!(resolve_choice(&ideas, None, 2), second);
    assert_eq!(resolve_choice(&ideas, Some("i#1"), 2), second);
    assert!(resolve_choice(&ideas, None, 3).is_err());
    assert!(resolve_choice(&ideas, Some("I#9"), 1).is_err());
    ideas.insert(
        "idea-2".into(),
        sample_idea("idea-2", "Other", IdeaStatus::Assessed),
    );
    let two = resolve_choice(&ideas, None, 1).unwrap_err();
    assert!(two.contains("I#1, I#2"), "{two}");
}
