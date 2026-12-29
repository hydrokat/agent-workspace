//! The cave fortress: what is drawn, and how agents come and go through the gate.

#![cfg(unix)]

use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::{AgentSlot, SlotRole, SlotStatus};
use tandem::foundry::tui::app::Snapshot;
use tandem::foundry::tui::dashboard::FoundryDashboard;
use tandem::foundry::tui::fortress::floor6::{HIT_FLOOR_AGENT_BASE, HIT_ROOM_BASE};
use tandem::foundry::tui::fortress::walkers::Place;
use tandem::foundry::tui::fortress::{Floor6Animator, Floor6State, FoundryRoom, render_floor6};
use tandem::foundry::tui::theme::ThemeName;
use tandem::ui::hits::{Hit, HitMap};

const NOW: f64 = 100_000.0;
const LONG_WALK: Duration = Duration::from_secs(5);

struct Floor {
    snapshot: Snapshot,
    animator: Floor6Animator,
    size: (u16, u16),
    theme: ThemeName,
    ascii: bool,
    selected: Option<u32>,
}

impl Floor {
    fn new(width: u16, height: u16, slots: Vec<AgentSlot>) -> Self {
        let mut floor = Self {
            snapshot: Snapshot::default(),
            animator: Floor6Animator::new(false),
            size: (width, height),
            theme: ThemeName::Foundry,
            ascii: false,
            selected: None,
        };
        floor.animator.fit(width, height - 1);
        for slot in slots {
            floor.put(slot);
        }
        floor.sync();
        floor
    }

    fn put(&mut self, slot: AgentSlot) {
        self.snapshot.slots.insert(slot.id.clone(), slot);
    }

    fn sync(&mut self) {
        self.animator.sync_snapshot(&self.snapshot);
    }

    fn change(&mut self, slot: AgentSlot) {
        self.put(slot);
        self.sync();
    }

    fn draw(&self) -> (String, HitMap) {
        let area = Rect::new(0, 0, self.size.0, self.size.1);
        let mut buf = Buffer::empty(area);
        let mut hits = HitMap::default();
        let palette = self.theme.palette();
        render_floor6(
            area,
            &mut buf,
            &Floor6State {
                snapshot: &self.snapshot,
                repo_scope: "ALL",
                selected_room: None,
                selected_agent: self.selected,
                show_bubbles: true,
                show_trails: true,
                show_packets: true,
                tick: 5,
                animator: Some(&self.animator),
                palette: &palette,
                focused: true,
                ascii: self.ascii,
                now: NOW,
            },
            &mut hits,
        );
        (text_of(&buf), hits)
    }

    fn screen(&self) -> String {
        self.draw().0
    }

    fn walking(&self, index: u32) -> bool {
        self.animator.motion(index).unwrap().in_transit()
    }

    fn place(&self, index: u32) -> Place {
        self.animator.motion(index).unwrap().to
    }
}

fn text_of(buf: &Buffer) -> String {
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn agent(index: u32, name: &str, room: &str, status: SlotStatus) -> AgentSlot {
    AgentSlot {
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: name.into(),
        dwarf_role: "Forge Master".into(),
        tech_role: "backend developer".into(),
        role: Some(SlotRole::Coder),
        status,
        current_task: (status == SlotStatus::Working).then(|| "t-001".into()),
        pid: None,
        heartbeat_at: None,
        room: room.into(),
        pos_x: 0,
        pos_y: 0,
        activity: String::new(),
        mood: "focused".into(),
        last_task: None,
        prs_merged: 0,
        repo_id: None,
        cli: None,
        model: None,
        tools: vec![],
        bubble: None,
        convo_log: vec![],
        idle_since: (status == SlotStatus::IdlePub).then_some(NOW - 250.0),
        despawned_at: None,
    }
}

fn working(index: u32, name: &str, room: &str) -> AgentSlot {
    agent(index, name, room, SlotStatus::Working)
}

fn idle(index: u32, name: &str) -> AgentSlot {
    agent(index, name, "FORGE", SlotStatus::IdlePub)
}

#[test]
fn caverns_show_every_room_the_gate_and_the_surface() {
    for (width, height) in [(75, 30), (110, 40), (200, 60)] {
        let floor = Floor::new(width, height, vec![working(1, "Urist Ironbeard", "FORGE")]);
        let screen = floor.screen();
        for text in [
            "FORGE",
            "WORKSHOP",
            "ARCHIVES",
            "TAVERN",
            "DEPOT",
            "BASTION",
            "SURFACE GATE",
            "SURFACE · OUTSIDE",
            "X-REPO SYNC CORRIDOR",
            "☺ Urist",
            "idle · 0 agents",
        ] {
            assert!(
                screen.contains(text),
                "{width}x{height} lacks {text}:\n{screen}"
            );
        }
    }
}

#[test]
fn small_panes_keep_the_boxes_with_idle_agents_in_their_rooms() {
    let floor = Floor::new(60, 18, vec![idle(1, "Nori Oakenshield")]);
    let screen = floor.screen();
    assert!(
        screen.contains('┌') && !screen.contains("SURFACE"),
        "{screen}"
    );
    assert!(screen.contains("Nori"), "{screen}");
}

#[test]
fn ascii_mode_draws_nothing_but_ascii() {
    let mut floor = Floor::new(
        90,
        32,
        vec![
            working(1, "Urist Ironbeard", "FORGE"),
            idle(2, "Nori Oakenshield"),
        ],
    );
    floor.ascii = true;
    floor.change(working(2, "Nori Oakenshield", "BASTION"));
    floor.animator.step();
    let screen = floor.screen();
    let map: String = screen.lines().skip(1).collect::<Vec<_>>().join("\n");
    let odd: String = map.chars().filter(|c| !c.is_ascii()).collect();
    assert!(odd.is_empty(), "{odd:?}\n{screen}");
}

#[test]
fn every_theme_and_size_draws_without_leaving_the_pane() {
    let slots: Vec<AgentSlot> = (1..30)
        .map(|index| idle(index, "Nori Oakenshield"))
        .collect();
    for theme in ThemeName::ALL {
        for (width, height) in [(36, 9), (66, 21), (75, 30), (300, 100)] {
            let mut floor = Floor::new(width, height, slots.clone());
            floor.theme = theme;
            floor.screen();
        }
    }
}

#[test]
fn rooms_and_agents_stay_clickable() {
    let floor = Floor::new(
        110,
        40,
        vec![
            working(1, "Urist Ironbeard", "FORGE"),
            idle(2, "Nori Oakenshield"),
        ],
    );
    let (screen, hits) = floor.draw();
    let find = |text: &str| {
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(text))
            .unwrap();
        let column = line[..line.find(text).unwrap()].chars().count();
        hits.at(column as u16, row as u16)
    };
    assert_eq!(find("Urist"), Some(Hit::Row(HIT_FLOOR_AGENT_BASE + 1)));
    assert_eq!(
        find("Nori idle 4m"),
        Some(Hit::Row(HIT_FLOOR_AGENT_BASE + 2))
    );
    for room in FoundryRoom::ALL {
        let hit = Some(Hit::Row(HIT_ROOM_BASE + room as usize));
        assert_eq!(find(&format!(" {} ", room.id())), hit);
    }
}

#[test]
fn agents_already_there_are_placed_and_new_ones_walk_in_from_the_surface() {
    let mut floor = Floor::new(110, 40, vec![working(1, "Urist Ironbeard", "BASTION")]);
    assert!(!floor.walking(1), "it was there when the dashboard opened");

    floor.change(working(2, "Nori Oakenshield", "BASTION"));
    assert!(floor.walking(2));
    let start = floor.animator.motion(2).unwrap().position;
    assert!(start.y < 0.1, "it starts outside: {start:?}");
    floor.animator.advance(LONG_WALK);
    assert!(!floor.walking(2));
    assert_eq!(floor.place(2), Place::Room(FoundryRoom::Bastion));
}

#[test]
fn an_idle_agent_walks_out_and_turns_back_when_it_gets_a_task() {
    let mut floor = Floor::new(110, 40, vec![working(1, "Urist Ironbeard", "DEPOT")]);
    floor.change(agent(1, "Urist Ironbeard", "DEPOT", SlotStatus::IdlePub));
    assert!(floor.walking(1));
    assert!(matches!(floor.place(1), Place::Surface(Some(_))));

    floor.animator.advance(Duration::from_millis(900));
    let midway = floor.animator.motion(1).unwrap().position;
    floor.change(working(1, "Urist Ironbeard", "FORGE"));
    let turned = floor.animator.motion(1).unwrap();
    assert_eq!(turned.to, Place::Room(FoundryRoom::Forge));
    assert!((turned.position.y - midway.y).abs() < 0.08, "no jump");
    floor.animator.advance(LONG_WALK);
    assert!(!floor.walking(1));
}

#[test]
fn idle_agents_keep_their_own_places_outside() {
    let mut floor = Floor::new(
        110,
        40,
        (1..5).map(|i| idle(i, "Nori Oakenshield")).collect(),
    );
    let places: Vec<Place> = (1..5).map(|index| floor.place(index)).collect();
    for (index, place) in places.iter().enumerate() {
        assert!(!places[index + 1..].contains(place), "{places:?}");
    }
    floor.change(working(2, "Nori Oakenshield", "FORGE"));
    assert_eq!([floor.place(1), floor.place(3)], [places[0], places[2]]);
    floor.change(idle(6, "Bram Deepdelver"));
    assert_eq!(floor.place(6), places[1], "the place that came free");
}

#[test]
fn more_idle_agents_than_places_are_counted() {
    let floor = Floor::new(
        75,
        30,
        (1..40).map(|i| idle(i, "Nori Oakenshield")).collect(),
    );
    assert!(floor.screen().contains("more idle"), "{}", floor.screen());
}

#[test]
fn a_despawned_agent_says_goodbye_and_leaves_but_a_dismissed_one_stays_listed() {
    let mut floor = Floor::new(
        110,
        40,
        vec![idle(1, "Nori Oakenshield"), idle(2, "Bram Deep")],
    );
    let mut gone = agent(
        1,
        "Nori Oakenshield",
        "FORGE",
        SlotStatus::TerminatedQuarters,
    );
    gone.despawned_at = Some(NOW);
    floor.change(gone);
    floor.change(agent(
        2,
        "Bram Deep",
        "FORGE",
        SlotStatus::TerminatedQuarters,
    ));
    let screen = floor.screen();
    assert!(
        screen.contains("○ « despawned") && !screen.contains("Nori"),
        "{screen}"
    );
    assert!(screen.contains("Bram Deep (dismissed)"), "{screen}");
    floor.animator.advance(LONG_WALK);
    assert!(!floor.screen().contains("despawned"));

    floor.change(working(1, "Nori Oakenshield", "FORGE"));
    assert!(floor.walking(1), "called back, it walks in again");
}

#[test]
fn the_guildmaster_never_goes_outside() {
    let mut master = idle(0, "Balin Copperbrow");
    master.tech_role = "orchestrator".into();
    master.room = "hall".into();
    let floor = Floor::new(110, 40, vec![master]);
    assert_eq!(floor.place(0), Place::Room(FoundryRoom::Tavern));
}

#[test]
fn reduced_motion_moves_agents_at_once() {
    let mut floor = Floor::new(110, 40, vec![working(1, "Urist Ironbeard", "FORGE")]);
    floor.animator.reduced_motion = true;
    floor.change(idle(1, "Urist Ironbeard"));
    assert!(!floor.walking(1));
    assert!(floor.screen().contains("Urist idle 4m"));
}

#[test]
fn a_resize_carries_walkers_on_and_keeps_idle_agents_outside() {
    let mut floor = Floor::new(
        110,
        40,
        vec![
            working(1, "Urist Ironbeard", "FORGE"),
            idle(2, "Nori Oakenshield"),
        ],
    );
    floor.change(working(1, "Urist Ironbeard", "BASTION"));
    floor.animator.advance(Duration::from_millis(500));
    for (width, height) in [(75, 30), (50, 15), (200, 60)] {
        floor.size = (width, height);
        floor.animator.fit(width, height - 1);
        floor.sync();
        floor.screen();
    }
    floor.animator.advance(LONG_WALK);
    assert!(!floor.walking(1));
    assert!(floor.screen().contains("Nori idle 4m"));
}

#[test]
fn what_an_agent_says_is_readable_in_a_narrow_room() {
    let mut master = working(0, "Balin Copperbrow", "TAVERN");
    master.bubble = Some("waiting for a free slot".into());
    for (width, height) in [(75, 30), (110, 40), (150, 46)] {
        let screen = Floor::new(width, height, vec![master.clone()]).screen();
        let words = ["waiting", "for a", "free slot"];
        assert!(
            words.iter().all(|text| screen.contains(text)),
            "{width}x{height}:\n{screen}"
        );
    }
}

#[test]
fn a_walker_does_not_write_over_the_signs() {
    let mut floor = Floor::new(110, 40, Vec::new());
    floor.change(working(1, "Urist Ironbeard", "BASTION"));
    for _ in 0..40 {
        floor.animator.advance(Duration::from_millis(100));
        let position = floor.animator.motion(1).unwrap().position;
        let screen = floor.screen();
        if position.y > 0.3 && position.y < 0.4 {
            assert!(screen.contains("SURFACE GATE"), "{screen}");
        }
    }
}

#[test]
fn the_dashboard_shows_agents_where_the_map_does() {
    let mut master = working(0, "Balin Copperbrow", "hall");
    master.tech_role = "orchestrator".into();
    master.dwarf_role = "Guildmaster".into();
    let mut gone = agent(
        3,
        "Gimli Hearthstone",
        "FORGE",
        SlotStatus::TerminatedQuarters,
    );
    gone.despawned_at = Some(NOW);
    let mut snapshot = Snapshot::default();
    for slot in [master, idle(1, "Nori Oakenshield"), gone] {
        snapshot.slots.insert(slot.id.clone(), slot);
    }
    snapshot.tui_state.selected_kind = Some("agent".into());
    snapshot.tui_state.selected_id = Some("0".into());
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(snapshot.clone());
    let area = Rect::new(0, 0, 140, 45);
    let frame = |dash: &mut FoundryDashboard| {
        let mut buf = Buffer::empty(area);
        dash.render(area, &mut buf);
        text_of(&buf)
    };

    let screen = frame(&mut dash);
    assert!(screen.contains("Guildmaster"), "{screen}");
    assert!(!screen.contains("Gimli"), "{screen}");
    let listed = |screen: &str, name: &str, place: &str| {
        screen
            .lines()
            .any(|line| line.contains(&format!("● {name}")) && line.contains(place))
    };
    assert!(listed(&screen, "Nori Oakenshield", "surface"), "{screen}");
    assert!(listed(&screen, "Balin Copperbrow", "TAVERN"), "{screen}");

    dash.apply_event(FoundryEvent::AgentSlotUpdated(working(
        5,
        "Bram Deep",
        "BASTION",
    )));
    dash.animate(Duration::from_millis(50));
    let screen = frame(&mut dash);
    assert!(
        screen.contains("Bram »"),
        "it walks in from the start:\n{screen}"
    );
}
