#![cfg(unix)]

mod common;

use std::fs;
use std::path::PathBuf;

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::tui::activities::{Library, seed};
use tandem::foundry::tui::app::{FoundryApp, Region, Snapshot};
use tandem::foundry::tui::fortress::map::{MIN_HEIGHT, MIN_WIDTH, Map, RoomId};
use tandem::foundry::tui::fortress::pathfind::{MAX_NODES, find_path};
use tandem::foundry::tui::fortress::sim::room_for;
use tandem::foundry::tui::personas::{DEFAULT_ROLES, PersonaOverrides, assign_persona};

fn slot(index: u32) -> AgentSlot {
    assign_persona(
        index,
        DEFAULT_ROLES[index as usize],
        &PersonaOverrides::default(),
    )
    .new_slot(index)
}

fn task(id: &str, retries: u32) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: None,
        sprint: None,
        code: "t-004".into(),
        title: "Parser".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status: TaskStatus::Coding,
        objectives_done: 2,
        objectives_total: 4,
        progress_pct: 50.0,
        worktree_path: None,
        branch_name: None,
        retry_count: retries,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn pull(task: &str, provider: VcsProvider) -> PullRequestRecord {
    PullRequestRecord {
        id: "pr-1".into(),
        task: Some(task.into()),
        provider,
        pr_number: 42,
        url: "https://github.com/o/r/pull/42".into(),
        head_branch: "b".into(),
        head_sha: "a".repeat(40),
        ci_status: "PENDING".into(),
        review_status: "PENDING".into(),
        staging_status: "PENDING".into(),
        state: PrState::Open,
        review_rounds: 0,
        open_review_issues: None,
        waiting_ci_since: None,
        title: None,
        author: None,
        repo_id: None,
        room_id: None,
        merge_set: None,
        merge_order: None,
        additions: 0,
        deletions: 0,
        diff_preview: None,
    }
}

fn snapshot(slots: impl IntoIterator<Item = AgentSlot>) -> Snapshot {
    let mut snapshot = Snapshot::default();
    for slot in slots {
        snapshot.slots.insert(slot.id.clone(), slot);
    }
    snapshot
}

fn library() -> Library {
    let tmp = TempDir::new();
    seed(tmp.path()).unwrap();
    Library::load(tmp.path())
}

fn app(snapshot: Snapshot, reduced_motion: bool) -> FoundryApp {
    let mut app = FoundryApp::new(reduced_motion);
    app.load(snapshot);
    app.set_activities(library());
    app
}

fn draw(app: &mut FoundryApp, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    buf
}

fn text(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The screen without the blank cell that follows each two-column symbol.
fn read(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| {
            let mut skip = 0;
            (0..buf.area.width)
                .filter_map(|x| {
                    let symbol = buf[(x, y)].symbol();
                    if skip > 0 {
                        skip -= 1;
                        return None;
                    }
                    skip = unicode_width::UnicodeWidthStr::width(symbol).saturating_sub(1);
                    Some(symbol)
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn ticks(app: &mut FoundryApp, count: usize) {
    for _ in 0..count {
        app.tick();
    }
}

#[test]
fn every_room_can_be_walked_to_from_every_other() {
    for (width, height) in [(MIN_WIDTH, MIN_HEIGHT), (105, 40), (180, 60)] {
        let map = Map::build(width, height).unwrap();
        for from in RoomId::ALL {
            for to in RoomId::ALL {
                let path = find_path(&map, map.entrance(from), map.entrance(to));
                assert!(path.is_some(), "{from:?} to {to:?} at {width}x{height}");
            }
        }
        for room in RoomId::ALL {
            let rect = map.room(room);
            assert!(rect.right() < width && rect.bottom() < height, "{room:?}");
            assert!(rect.width >= 4 && rect.height >= 4, "{room:?} {rect:?}");
        }
    }
    assert!(Map::build(MIN_WIDTH - 1, 40).is_none());
    assert!(Map::build(100, MIN_HEIGHT - 1).is_none());
}

#[test]
fn astar_pathfinder_bounded_on_blocked_map() {
    let map = Map::build(105, 40).unwrap();
    assert_eq!(
        find_path(&map, (0, 0), map.entrance(RoomId::Pub)),
        None,
        "a wall"
    );
    assert_eq!(
        find_path(&map, map.entrance(RoomId::Pub), (500, 500)),
        None,
        "outside"
    );

    let huge = Map::build(400, 200).unwrap();
    const { assert!(400 * 200 > MAX_NODES) };
    let far = find_path(
        &huge,
        huge.entrance(RoomId::Archives),
        huge.entrance(RoomId::Quarters),
    );
    assert!(far.is_none_or(|path| path.len() <= MAX_NODES));
}

#[test]
fn a_dwarfs_room_follows_what_it_is_doing() {
    let mut worker = slot(1);
    let mut snapshot = snapshot([worker.clone()]);
    for (status, expected) in [
        (SlotStatus::Working, RoomId::Forges),
        (SlotStatus::BlockedUser, RoomId::Forges),
        (SlotStatus::PausedHotfix, RoomId::Forges),
        (SlotStatus::IdlePub, RoomId::Pub),
        (SlotStatus::TerminatedQuarters, RoomId::Quarters),
    ] {
        worker.status = status;
        assert_eq!(room_for(&worker, &snapshot), expected, "{status:?}");
    }

    worker.status = SlotStatus::Working;
    worker.current_task = Some("t".into());
    snapshot
        .prs
        .insert("pr-1".into(), pull("t", VcsProvider::Github));
    assert_eq!(room_for(&worker, &snapshot), RoomId::Anvil, "carrying a PR");

    for (index, expected) in [(0, RoomId::Hall), (4, RoomId::Archives), (6, RoomId::Anvil)] {
        let mut busy = slot(index);
        busy.status = SlotStatus::Working;
        assert_eq!(room_for(&busy, &snapshot), expected, "{}", busy.tech_role);
    }
}

#[test]
fn the_fortress_shows_seven_rooms_and_each_dwarf_over_its_technical_role() {
    let mut app = app(snapshot((0..7).map(slot)), false);
    let shown = read(&draw(&mut app, 180, 52));

    for room in [
        "SPEC ARCHIVES",
        "ORCHESTRATOR HALL",
        "WORKTREE FORGES",
        "INTEGRATOR ANVIL",
        "STAGING DOCK",
        "COPPER TANKARD PUB",
        "DWARVEN QUARTERS",
    ] {
        assert!(shown.contains(room), "{room}: {shown}");
    }
    let lines: Vec<&str> = shown.lines().collect();
    for index in 0..7u32 {
        let dwarf = slot(index);
        let first = dwarf.dwarf_name.split(' ').next().unwrap();
        let (row, column) = lines
            .iter()
            .enumerate()
            .find_map(|(row, line)| line.find(first).map(|at| (row, line[..at].chars().count())))
            .unwrap_or_else(|| panic!("{first}: {shown}"));
        assert!(
            lines[row].contains(&dwarf.dwarf_role),
            "{first}: {}",
            lines[row]
        );
        let below: String = lines[row + 1]
            .chars()
            // The glyph and label stand between the seat's edge and the name.
            .skip(column.saturating_sub(16))
            .collect();
        assert!(below.contains('└'), "{first}: {below}");
    }
}

#[test]
fn emoji_wide_chars_preserve_border_alignment() {
    let plain = draw(&mut app(snapshot([slot(1), slot(2)]), true), 160, 48);
    let mut hostile: Vec<AgentSlot> = vec![slot(1), slot(2)];
    for dwarf in &mut hostile {
        dwarf.dwarf_name = "👨\u{200d}👩\u{200d}👧 漢字 ⚒\u{fe0f} ".repeat(20);
        dwarf.dwarf_role = "\x1b[31m龍龍龍龍龍龍龍龍龍龍龍龍龍龍龍\n".repeat(4);
        dwarf.tech_role = "backend developer 漢漢漢漢漢漢漢漢漢漢漢漢漢漢漢漢漢漢漢漢".into();
    }
    let crafted = draw(&mut app(snapshot(hostile), true), 160, 48);

    let walls = ["║", "╔", "╗", "╚", "╝", "▓", "│"];
    for y in 0..48 {
        for x in 0..160 {
            if walls.contains(&plain[(x, y)].symbol()) {
                assert_eq!(
                    crafted[(x, y)].symbol(),
                    plain[(x, y)].symbol(),
                    "wall at {x},{y}:\n{}",
                    text(&crafted)
                );
            }
        }
    }
    assert!(!text(&crafted).contains('\x1b'));
}

#[test]
fn a_woken_dwarf_walks_out_of_quarters_through_the_hall_to_the_forges() {
    let mut sleeper = slot(1);
    sleeper.status = SlotStatus::TerminatedQuarters;
    let mut app = app(snapshot([sleeper.clone()]), false);
    draw(&mut app, 160, 48);
    assert_eq!(app.fortress().room_of(1), Some(RoomId::Quarters));

    sleeper.status = SlotStatus::WakingUp;
    app.apply(FoundryEvent::AgentSlotUpdated(sleeper));
    let shown = read(&draw(&mut app, 160, 48));
    assert!(shown.contains("Time to forge!"), "{shown}");

    // Walking past a wall must never paint over it.
    let walls = |app: &mut FoundryApp| text(&draw(app, 160, 48)).matches('║').count();
    let standing = walls(&mut app);
    let mut visited = Vec::new();
    for _ in 0..600 {
        app.tick();
        assert_eq!(walls(&mut app), standing, "a wall was painted over");
        if let Some(room) = app.fortress().room_of(1)
            && visited.last() != Some(&room)
        {
            visited.push(room);
        }
    }
    let at = |room| visited.iter().position(|r| *r == room);
    assert!(
        at(RoomId::Hall).is_some() && at(RoomId::Hall) < at(RoomId::Forges),
        "{visited:?}"
    );
    assert_eq!(visited.last(), Some(&RoomId::Forges), "{visited:?}");
    let arrived = read(&draw(&mut app, 160, 48));
    assert!(
        arrived.contains("[READY]") && !arrived.contains("[WAKING]"),
        "no worker is started, so it waits at the forge: {arrived}"
    );
}

#[test]
fn dwarves_walk_between_rooms_unless_motion_is_reduced() {
    for reduced in [false, true] {
        let mut dwarf = slot(1);
        let mut app = app(snapshot([dwarf.clone()]), reduced);
        draw(&mut app, 160, 48);
        let start = app.fortress().position_of(1).unwrap();

        dwarf.status = SlotStatus::TerminatedQuarters;
        app.apply(FoundryEvent::AgentSlotUpdated(dwarf));
        app.tick();
        let after_one = app.fortress().room_of(1);
        assert_ne!(app.fortress().position_of(1), Some(start));
        if reduced {
            assert_eq!(after_one, Some(RoomId::Quarters));
        } else {
            assert_ne!(after_one, Some(RoomId::Quarters), "still on the way");
            ticks(&mut app, 200);
            assert_eq!(app.fortress().room_of(1), Some(RoomId::Quarters));
        }
    }
}

#[test]
fn idle_dwarves_talk_in_the_pub_and_dismissed_ones_keep_busy_in_quarters() {
    let mut sleeper = slot(3);
    sleeper.status = SlotStatus::TerminatedQuarters;
    let mut talker = slot(1);
    talker.last_task = Some("t".into());
    let mut snapshot = snapshot([talker, slot(2), sleeper]);
    snapshot.tasks.insert("t".into(), task("t", 2));
    let mut app = app(snapshot, false);

    let mut seen = String::new();
    for _ in 0..1500 {
        ticks(&mut app, 4);
        seen.push_str(&read(&draw(&mut app, 180, 52)));
    }
    assert!(
        seen.contains("retries") || seen.contains("Bone dice"),
        "the pub talks"
    );
    assert!(!seen.contains("{last_task}") && !seen.contains("{mood}"));
    for busy in [
        "zzz",
        "mushrooms",
        "skewer",
        "rune",
        "Annals",
        "constellation",
    ] {
        if seen.contains(busy) {
            return;
        }
    }
    panic!("nobody did anything in Quarters");
}

#[test]
fn quarters_and_pub_simulation_uses_zero_tokens() {
    let mut pending = vec![
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/foundry/tui/fortress"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/foundry/tui/activities"),
    ];
    let mut checked = 0;
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        checked += 1;
        for needle in [
            "AgentSession",
            "factory::sdk",
            "Command::new",
            "WorkerRunner",
            "Repo<",
        ] {
            assert!(!source.contains(needle), "{} uses {needle}", path.display());
        }
    }
    assert!(checked >= 7, "{checked}");
}

#[test]
fn status_is_said_in_words_as_well_as_symbols() {
    let mut blocked = slot(1);
    blocked.status = SlotStatus::BlockedUser;
    let mut paused = slot(2);
    paused.status = SlotStatus::PausedHotfix;
    let mut carrying = slot(6);
    carrying.status = SlotStatus::Working;
    carrying.current_task = Some("t".into());
    let mut snapshot = snapshot([blocked, paused, carrying]);
    snapshot.tasks.insert("t".into(), task("t", 0));
    snapshot
        .prs
        .insert("pr-1".into(), pull("t", VcsProvider::Gitlab));
    let shown = read(&draw(&mut app(snapshot, false), 180, 52));

    for label in ["💬❓ [BLOCKED]", "[PAUSED]", "[MR]", "2/4"] {
        assert!(shown.contains(label), "{label}: {shown}");
    }
}

#[test]
fn a_narrow_screen_lists_the_rooms_with_the_same_roles() {
    let mut app = app(snapshot((0..7).map(slot)), false);
    app.handle_key(&KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    app.handle_key(&KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    let shown = read(&draw(&mut app, 70, 48));
    for part in [
        "ORCHESTRATOR HALL",
        "COPPER TANKARD PUB",
        "High Thane",
        "└ orchestrator",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }

    let top = shown.clone();
    for _ in 0..6 {
        app.handle_key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_ne!(
        read(&draw(&mut app, 70, 20)),
        top,
        "the list scrolls to the selection"
    );
}

#[test]
fn a_dwarf_is_selected_by_click_and_by_arrow_keys() {
    let mut app = app(snapshot([slot(1), slot(2)]), true);
    let buf = draw(&mut app, 180, 52);
    let shown = text(&buf);
    let (row, column) = shown
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.find("Doren")
                .map(|at| (row, line[..at].chars().count()))
        })
        .unwrap();
    app.handle_mouse(&MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.fortress().selected(), Some(2));
    assert_eq!(
        app.inspect().map(|log| log.slot()),
        Some(2),
        "its log opens"
    );
    app.handle_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    app.handle_key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.fortress().selected(), Some(1), "wraps to the first");
}

#[test]
fn ticks_repaint_only_the_canvas_and_only_when_something_moved() {
    let mut idle = app(snapshot(std::iter::empty()), true);
    draw(&mut idle, 160, 48);
    ticks(&mut idle, 50);
    assert!(!idle.is_dirty(), "nothing to animate, nothing to paint");

    let mut busy = app(snapshot([slot(1), slot(2)]), false);
    draw(&mut busy, 160, 48);
    let chat = busy.paint_count(Region::Chat);
    let canvas = busy.paint_count(Region::Canvas);
    ticks(&mut busy, 100);
    assert!(busy.is_dirty());
    draw(&mut busy, 160, 48);
    assert_eq!(busy.paint_count(Region::Chat), chat);
    assert_eq!(busy.paint_count(Region::Canvas), canvas + 1);
}
