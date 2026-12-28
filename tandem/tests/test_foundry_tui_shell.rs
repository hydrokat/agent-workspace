#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::store::live::{BUS_CAPACITY, FoundryEvent, LiveBridge};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::{FakeFoundryDb, Table};
use tandem::foundry::tui::app::{
    FRAME_FLOOR, Focus, FoundryApp, FrameClock, Link, Region, Snapshot,
};
use tandem::foundry::tui::layout::{FOOTER_ROWS, Tab, regions};
use tandem::foundry::tui::{Runtime, load_snapshot};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        // Short, because Unix socket paths have a small length limit.
        let path =
            PathBuf::from("/tmp").join(format!("ft-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn text(buf: &Buffer) -> String {
    let area = buf.area;
    (area.y..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn draw(app: &mut FoundryApp, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    text(&buf)
}

fn live_app() -> FoundryApp {
    let mut app = FoundryApp::new(false);
    app.load(Snapshot::default());
    app
}

fn run_record(id: &str, tokens: u64) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        task: "t-001".into(),
        sprint: None,
        runner_type: RunnerType::LocalWorktree,
        external_run_id: None,
        status: "RUNNING".into(),
        tokens_used: tokens,
        cost_usd: 0.0,
        log_path: None,
        failure_kind: None,
        route: None,
        cost_source: None,
    }
}

#[test]
fn wide_layout_splits_one_to_two_with_strip_and_footer_on_the_right() {
    for (width, height) in [(160, 48), (120, 36), (110, 30)] {
        let area = Rect::new(0, 0, width, height);
        let r = regions(area, Tab::Chat);
        let chat = r.chat.unwrap();
        let canvas = r.canvas.unwrap();
        let strip = r.strip.unwrap();

        assert!(r.tabs.is_none());
        assert_eq!(chat, Rect::new(0, 0, width / 3, height));
        assert_eq!(canvas.x, chat.width);
        assert_eq!(canvas.width, width - chat.width);
        assert_eq!(strip, Rect::new(canvas.x, canvas.bottom(), canvas.width, 1));
        assert_eq!(
            r.footer,
            Rect::new(canvas.x, strip.bottom(), canvas.width, FOOTER_ROWS)
        );
        assert_eq!(r.footer.bottom(), height);
    }
}

#[test]
fn narrow_layout_shows_one_pane_under_a_tab_bar_with_a_pinned_footer() {
    let area = Rect::new(0, 0, 80, 24);
    let chat = regions(area, Tab::Chat);
    let fortress = regions(area, Tab::Fortress);

    assert_eq!(chat.tabs, Some(Rect::new(0, 0, 80, 1)));
    assert_eq!(chat.chat, Some(Rect::new(0, 1, 80, 20)));
    assert!(chat.canvas.is_none() && chat.strip.is_none());
    assert_eq!(fortress.canvas, Some(Rect::new(0, 1, 80, 19)));
    assert_eq!(fortress.strip, Some(Rect::new(0, 20, 80, 1)));
    assert!(fortress.chat.is_none());
    assert_eq!(chat.footer, Rect::new(0, 21, 80, 3));
    assert_eq!(fortress.footer, chat.footer);
}

#[test]
fn tiny_areas_never_produce_regions_outside_the_frame() {
    for (width, height) in [(0, 0), (1, 1), (5, 3), (120, 2)] {
        let area = Rect::new(0, 0, width, height);
        let r = regions(area, Tab::Fortress);
        for rect in [r.tabs, r.chat, r.canvas, r.strip, Some(r.footer)]
            .into_iter()
            .flatten()
        {
            assert!(rect.right() <= width && rect.bottom() <= height, "{rect:?}");
        }
        draw(&mut live_app(), width, height);
    }
}

#[test]
fn the_frame_names_its_panes_and_marks_the_focused_one() {
    let mut app = live_app();
    let wide = draw(&mut app, 160, 48);
    assert!(wide.contains("FACTORY CHAT & INBOX [FOCUSED]"), "{wide}");
    assert!(wide.contains("THE FOUNDRY"), "{wide}");

    app.handle_key(&key(KeyCode::Tab));
    app.handle_key(&key(KeyCode::Tab));
    assert_eq!(app.focus(), Focus::Fortress);
    let wide = draw(&mut app, 160, 48);
    assert!(!wide.contains("INBOX [FOCUSED]"), "{wide}");
    assert!(wide.contains("THE FOUNDRY [IDLE] [FOCUSED]"), "{wide}");
}

#[test]
fn narrow_tabs_switch_by_key_and_by_click_when_the_input_is_not_focused() {
    let mut app = live_app();
    assert!(draw(&mut app, 80, 24).contains("[1: Chat & Inbox]"));
    assert_eq!(app.tab(), Tab::Chat);

    app.handle_key(&key(KeyCode::Tab));
    app.handle_key(&key(KeyCode::Char('2')));
    assert_eq!(app.tab(), Tab::Fortress);
    assert!(draw(&mut app, 80, 24).contains("THE FOUNDRY"));

    let shown = draw(&mut app, 80, 24);
    let column = shown.lines().next().unwrap().find("1: Chat").unwrap() as u16;
    app.handle_mouse(&click(column, 0));
    assert_eq!(app.tab(), Tab::Chat);
}

#[test]
fn q_quits_only_outside_the_input_and_ctrl_c_always_quits() {
    let mut app = live_app();
    app.handle_key(&key(KeyCode::Char('q')));
    assert!(!app.should_quit(), "q typed into the input is text");

    app.handle_key(&key(KeyCode::Tab));
    app.handle_key(&key(KeyCode::Char('q')));
    assert!(app.should_quit());

    let mut app = live_app();
    app.handle_key(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.should_quit());
}

#[test]
fn an_event_repaints_only_the_regions_it_changes() {
    let mut app = live_app();
    draw(&mut app, 160, 48);
    assert!(!app.is_dirty());
    let counts = |app: &FoundryApp| {
        [Region::Chat, Region::Canvas, Region::Strip, Region::Footer].map(|r| app.paint_count(r))
    };
    let first = counts(&app);

    draw(&mut app, 160, 48);
    assert_eq!(counts(&app), first, "a clean frame repaints nothing");

    app.apply(FoundryEvent::WorkerRunUpdated(run_record("run-1", 500)));
    assert!(app.is_dirty());
    draw(&mut app, 160, 48);
    let after = counts(&app);
    assert_eq!(after[0], first[0], "chat is untouched by token usage");
    assert_eq!(after[3], first[3] + 1, "footer shows token usage");

    draw(&mut app, 120, 36);
    assert!(
        counts(&app).iter().zip(after).all(|(now, was)| *now > was),
        "a resize repaints everything"
    );
}

#[test]
fn a_cached_region_is_copied_into_a_fresh_frame() {
    let mut app = live_app();
    let first = draw(&mut app, 160, 48);
    assert_eq!(draw(&mut app, 160, 48), first);
}

#[test]
fn a_hotfix_is_announced_in_the_header() {
    let mut app = live_app();
    app.apply(FoundryEvent::StateChanged(FactoryState {
        status: FactoryStatus::HotfixPreempt,
        current_sprint: Some("hf-1234".into()),
        ..FactoryState::default()
    }));
    let shown = draw(&mut app, 160, 48);
    assert!(shown.contains("hf-1234"), "{shown}");
    assert!(shown.contains("[HOTFIX]"), "{shown}");
}

#[test]
fn a_removed_record_leaves_the_snapshot() {
    let mut app = live_app();
    app.apply(FoundryEvent::WorkerRunUpdated(run_record("run-1", 5)));
    assert_eq!(app.snapshot().runs.len(), 1);
    app.apply(FoundryEvent::Removed {
        table: Table::WorkerRun,
        id: "run-1".into(),
    });
    assert!(app.snapshot().runs.is_empty());
}

#[test]
fn the_frame_clock_coalesces_a_burst_to_thirty_frames_a_second() {
    let start = Instant::now();
    let mut clock = FrameClock::default();
    assert_eq!(clock.wait(start), Duration::ZERO);
    clock.painted(start);

    let soon = start + Duration::from_millis(10);
    assert_eq!(clock.wait(soon), FRAME_FLOOR - Duration::from_millis(10));
    assert_eq!(clock.wait(start + FRAME_FLOOR), Duration::ZERO);
    assert!(FRAME_FLOOR >= Duration::from_millis(33));
}

#[test]
fn a_missed_event_shows_a_resync_banner_until_a_snapshot_loads() {
    let mut app = live_app();
    assert_eq!(app.link(), Link::Live);
    app.apply(FoundryEvent::ResyncRequired);
    assert!(app.needs_resync());
    assert!(draw(&mut app, 160, 48).contains("Resyncing"));

    app.load(Snapshot::default());
    assert!(!app.needs_resync());
    assert!(!draw(&mut app, 160, 48).contains("Resyncing"));
}

#[test]
fn a_new_app_says_it_is_connecting() {
    let mut app = FoundryApp::new(false);
    assert_eq!(app.link(), Link::Connecting);
    assert!(draw(&mut app, 160, 48).contains("Connecting"));
}

#[tokio::test]
async fn lagged_event_stream_resyncs_cleanly() {
    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db.clone());
    let bridge = LiveBridge::start(db).await.unwrap();
    let mut events = bridge.subscribe();

    for n in 0..BUS_CAPACITY + 200 {
        repo.put(run_record(&format!("run-{n:05}"), 1))
            .await
            .unwrap();
        if n % 100 == 0 {
            tokio::task::yield_now().await;
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut app = live_app();
    let first = events.recv().await.unwrap();
    assert_eq!(first, FoundryEvent::ResyncRequired);
    app.apply(first);
    app.load(load_snapshot(&repo).await.unwrap());

    assert_eq!(app.snapshot().runs.len(), BUS_CAPACITY + 200);
    assert!(!app.needs_resync());
}

#[test]
fn a_burst_of_updates_stays_inside_the_frame_budget() {
    let mut app = live_app();
    draw(&mut app, 160, 48);
    // 500 events a second is about 17 per 33 ms frame.
    let frames = 60;
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    let started = Instant::now();
    for frame in 0..frames {
        for n in 0..17 {
            app.apply(FoundryEvent::WorkerRunUpdated(run_record(
                &format!("run-{}", n % 8),
                frame * 17 + n,
            )));
        }
        app.render(area, &mut buf);
    }
    let average = started.elapsed() / frames as u32;
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(40)
    } else {
        Duration::from_millis(4)
    };
    assert!(average < budget, "{average:?} per frame");
}

#[test]
fn render_path_performs_zero_blocking_io() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/foundry/tui");
    let mut pending = vec![dir.join("app.rs"), dir.join("layout.rs")];
    for extra in [
        "chat_pane.rs",
        "force_merge_modal.rs",
        "footer.rs",
        "personas.rs",
        "fortress",
    ] {
        pending.push(dir.join(extra));
    }
    let banned = [
        "std::fs",
        "fs::read",
        "Command::new",
        ".await",
        "block_on",
        "Repo<",
    ];
    let mut checked = 0;
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if let Ok(source) = fs::read_to_string(&path) {
            checked += 1;
            for needle in banned {
                assert!(
                    !source.contains(needle),
                    "{} contains {needle}",
                    path.display()
                );
            }
        }
    }
    assert!(checked >= 2);
}

#[test]
fn foundry_opens_the_tui_without_an_action_and_keeps_act() {
    use tandem::cli::{Cli, Command as Sub};

    let parsed = Cli::try_parse_from(["tandem", "foundry"]).unwrap();
    let Some(Sub::Foundry(args)) = parsed.command else {
        panic!("expected the foundry command");
    };
    assert!(args.action.is_none() && !args.reduced_motion);

    let parsed = Cli::try_parse_from(["tandem", "foundry", "--reduced-motion"]).unwrap();
    let Some(Sub::Foundry(args)) = parsed.command else {
        panic!("expected the foundry command");
    };
    assert!(args.reduced_motion);

    let parsed = Cli::try_parse_from(["tandem", "foundry", "act", "query"]).unwrap();
    let Some(Sub::Foundry(args)) = parsed.command else {
        panic!("expected the foundry command");
    };
    assert!(args.action.is_some());
}

#[test]
fn foundry_without_a_terminal_refuses_and_creates_nothing() {
    let tmp = TempDir::new();
    let out = Command::new(env!("CARGO_BIN_EXE_tandem"))
        .arg("foundry")
        .current_dir(&tmp.0)
        .env("TANDEM_WORKSPACE", &tmp.0)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("needs a terminal"), "{message}");
    assert!(!tmp.0.join(".factory").exists());
}

#[tokio::test]
async fn the_runtime_owns_the_database_and_socket_and_releases_both() {
    let tmp = TempDir::new();
    let runtime = Runtime::start(&tmp.0).await.unwrap();
    let socket = runtime.socket().to_path_buf();
    assert!(socket.exists());
    assert!(tmp.0.join(".factory/state.db").is_dir());

    let second = Runtime::start(&tmp.0).await;
    let error = second.err().expect("one owner per workspace").to_string();
    assert!(error.contains("already open"), "{error}");

    runtime.shutdown().await;
    assert!(!socket.exists());
    Runtime::start(&tmp.0).await.unwrap().shutdown().await;
}
