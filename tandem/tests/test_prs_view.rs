mod common;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use common::TempDir;
use tandem::coordination::store::CoordStore;
use tandem::prs::{EMPTY_MESSAGE, GhRun, GhRunner, RunError, StateFilter};
use tandem::prs_view::PrsApp;
use tandem::sidebar::app::SidebarApp;
use tandem::sidebar::model::SidebarRow;
use tandem::tmux::client::{Result as TmuxResult, TmuxClient, TmuxRunner};
use tandem::tmux::layout::Layout;
use tandem::ui::link::{LinkError, UrlSpawner, open_pr_url};

const OPEN: &str = include_str!("fixtures/prs/gh-open.json");
const CLOSED: &str = include_str!("fixtures/prs/gh-closed.json");
const MERGED: &str = include_str!("fixtures/prs/gh-merged.json");

#[derive(Default)]
struct RecordingSpawner {
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl UrlSpawner for RecordingSpawner {
    fn spawn(&self, program: &str, args: &[&str]) -> io::Result<()> {
        self.calls.lock().unwrap().push((
            program.to_string(),
            args.iter().map(|a| a.to_string()).collect(),
        ));
        Ok(())
    }
}

impl RecordingSpawner {
    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

fn workspace(codebases: &[&str]) -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::create_dir_all(ws.join("codebase-symlinks")).unwrap();
    for name in codebases {
        let target = tmp.path().join(name);
        std::fs::create_dir_all(target.join(".git")).unwrap();
        std::os::unix::fs::symlink(&target, ws.join("codebase-symlinks").join(name)).unwrap();
    }
    (tmp, ws)
}

fn ok(body: &str) -> Result<GhRun, RunError> {
    Ok(GhRun {
        code: 0,
        stdout: body.to_string(),
        stderr: String::new(),
    })
}

fn fixture_runner() -> GhRunner {
    Arc::new(|_cwd, args| {
        let state = &args[args.iter().position(|a| a == "--state").unwrap() + 1];
        match state.as_str() {
            "open" => ok(OPEN),
            "closed" => ok(CLOSED),
            _ => ok(MERGED),
        }
    })
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 0, 0, 0).unwrap()
}

fn app_with(ws: &Path, runner: GhRunner) -> PrsApp {
    let mut app = PrsApp::new(ws.to_path_buf(), runner).with_now(now());
    settle(&mut app);
    app
}

fn settle(app: &mut PrsApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.is_loading() {
        app.poll();
        assert!(Instant::now() < deadline, "fetch never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
    app.poll();
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn click(x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

fn draw(app: &mut PrsApp, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.render(f.area(), f.buffer_mut())).unwrap();
    term.backend().buffer().clone()
}

fn lines(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| {
                    buf.cell((x, y))
                        .map(|c| c.symbol().to_string())
                        .unwrap_or_default()
                })
                .collect::<String>()
        })
        .collect()
}

fn text(buf: &Buffer) -> String {
    lines(buf).join("\n")
}

fn find(buf: &Buffer, needle: &str) -> (u16, u16) {
    for (y, line) in lines(buf).iter().enumerate() {
        if let Some(byte) = line.find(needle) {
            return (line[..byte].chars().count() as u16, y as u16);
        }
    }
    panic!("{needle:?} not found in:\n{}", text(buf));
}

#[test]
fn renders_tabs_filter_and_github_style_rows() {
    let (_t, ws) = workspace(&["alpha"]);
    let mut app = app_with(&ws, fixture_runner());
    let rendered = text(&draw(&mut app, 100, 24));

    assert!(rendered.contains("Pull Requests"));
    assert!(rendered.contains("[ws]"));
    assert!(rendered.contains("alpha"));
    assert!(rendered.contains("(●) Open"));
    assert!(rendered.contains("( ) Closed"));
    assert!(rendered.contains("ci: move all jobs to the self-hosted fleet-ci runner"));
    assert!(rendered.contains("#27 · hydrokat opened on Oct 24 · ✗ 0/3"));
    assert!(rendered.contains("#28 · hydrokat opened 2 weeks ago · ● 1/3"));
    assert!(rendered.contains("#29 · someone opened 1 week ago · ✓ 3/3"));
    assert!(rendered.contains("◌"));
}

#[test]
fn narrow_width_uses_compact_tab_indicator() {
    let (_t, ws) = workspace(&["alpha"]);
    let mut app = app_with(&ws, fixture_runner());
    let rendered = text(&draw(&mut app, 50, 20));
    assert!(rendered.contains("‹ 1/2 ws ›"));
    assert!(!rendered.contains("[ws]"));
}

#[test]
fn keys_switch_repositories_and_wrap() {
    let (_t, ws) = workspace(&["alpha", "beta"]);
    let mut app = app_with(&ws, fixture_runner());
    assert_eq!(app.repo_names(), ["ws", "alpha", "beta"]);

    app.handle_key(&key(KeyCode::Tab));
    assert_eq!(app.active_repo(), 1);
    app.handle_key(&key(KeyCode::Right));
    assert_eq!(app.active_repo(), 2);
    app.handle_key(&key(KeyCode::Right));
    assert_eq!(app.active_repo(), 0);
    app.handle_key(&key(KeyCode::Left));
    assert_eq!(app.active_repo(), 2);
    app.handle_key(&key(KeyCode::Char('2')));
    assert_eq!(app.active_repo(), 1);
    app.handle_key(&key(KeyCode::Char('9')));
    assert_eq!(app.active_repo(), 1);
}

#[test]
fn switching_repo_resets_selection() {
    let (_t, ws) = workspace(&["alpha"]);
    let mut app = app_with(&ws, fixture_runner());
    app.handle_key(&key(KeyCode::Down));
    app.handle_key(&key(KeyCode::Down));
    assert_eq!(app.selected(), 2);
    app.handle_key(&key(KeyCode::Tab));
    assert_eq!(app.selected(), 0);
}

#[test]
fn selection_moves_with_arrows_and_vim_keys_and_clamps() {
    let (_t, ws) = workspace(&[]);
    let mut app = app_with(&ws, fixture_runner());
    app.handle_key(&key(KeyCode::Char('j')));
    app.handle_key(&key(KeyCode::Down));
    app.handle_key(&key(KeyCode::Down));
    assert_eq!(app.selected(), 2);
    app.handle_key(&key(KeyCode::Char('k')));
    assert_eq!(app.selected(), 1);
    app.handle_key(&key(KeyCode::Up));
    app.handle_key(&key(KeyCode::Up));
    assert_eq!(app.selected(), 0);
}

#[test]
fn closed_filter_fetches_closed_and_merged_and_renders_verbs() {
    let (_t, ws) = workspace(&[]);
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let runner: GhRunner = Arc::new(move |_cwd, args| {
        let state = args[args.iter().position(|a| a == "--state").unwrap() + 1].clone();
        log.lock().unwrap().push(state.clone());
        match state.as_str() {
            "open" => ok(OPEN),
            "closed" => ok(CLOSED),
            _ => ok(MERGED),
        }
    });
    let mut app = app_with(&ws, runner);
    app.handle_key(&key(KeyCode::Char('c')));
    assert_eq!(app.filter(), StateFilter::Closed);
    settle(&mut app);

    let rendered = text(&draw(&mut app, 100, 24));
    assert!(rendered.contains("(●) Closed"));
    assert!(rendered.contains("#20 · hydrokat merged 3 weeks ago · ✓ 1/1"));
    assert!(rendered.contains("#21 · hydrokat closed on Oct 30"));
    assert!(rendered.contains("✓ fix: stale sidebar"));
    assert!(rendered.contains("✗ wip: abandoned experiment"));

    let calls = seen.lock().unwrap().clone();
    assert!(calls.contains(&"closed".to_string()) && calls.contains(&"merged".to_string()));

    app.handle_key(&key(KeyCode::Char('o')));
    assert_eq!(app.filter(), StateFilter::Open);
    settle(&mut app);
    assert!(text(&draw(&mut app, 100, 24)).contains("#27"));
}

#[test]
fn enter_opens_the_selected_pr_in_the_browser() {
    let (_t, ws) = workspace(&[]);
    let mut app = app_with(&ws, fixture_runner());
    let spawner = RecordingSpawner::default();
    app.handle_key(&key(KeyCode::Down));
    app.handle_key_with(&key(KeyCode::Enter), "macos", &spawner);

    assert_eq!(
        spawner.calls(),
        vec![(
            "open".to_string(),
            vec!["https://github.com/hydrokat/agent-workspace/pull/28".to_string()]
        )]
    );
    assert_eq!(app.status_msg(), Some("Opened #28 in browser"));
    assert!(text(&draw(&mut app, 100, 24)).contains("Opened #28 in browser"));
}

#[test]
fn clicking_either_line_of_a_row_opens_it() {
    let (_t, ws) = workspace(&[]);
    let mut app = app_with(&ws, fixture_runner());
    let buf = draw(&mut app, 100, 24);
    let spawner = RecordingSpawner::default();

    let (x, title_y) = find(&buf, "docs: update readme");
    app.handle_mouse_with(&click(x, title_y), "linux", &spawner);
    let (x, meta_y) = find(&buf, "#27 · hydrokat");
    app.handle_mouse_with(&click(x, meta_y), "linux", &spawner);

    let calls = spawner.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "xdg-open");
    assert_eq!(
        calls[0].1[0],
        "https://github.com/hydrokat/agent-workspace/pull/29"
    );
    assert_eq!(
        calls[1].1[0],
        "https://github.com/hydrokat/agent-workspace/pull/27"
    );
}

#[test]
fn clicking_tabs_and_filter_works() {
    let (_t, ws) = workspace(&["alpha"]);
    let mut app = app_with(&ws, fixture_runner());
    let buf = draw(&mut app, 100, 24);
    let spawner = RecordingSpawner::default();

    let (x, y) = find(&buf, "alpha");
    app.handle_mouse_with(&click(x + 1, y), "linux", &spawner);
    assert_eq!(app.active_repo(), 1);

    let buf = draw(&mut app, 100, 24);
    let (x, y) = find(&buf, "Closed");
    app.handle_mouse_with(&click(x, y), "linux", &spawner);
    assert_eq!(app.filter(), StateFilter::Closed);
    assert!(spawner.calls().is_empty());
}

#[test]
fn empty_and_unavailable_repos_show_the_fixed_message() {
    let (_t, ws) = workspace(&["alpha"]);
    let runner: GhRunner = Arc::new(|cwd, _args| {
        if cwd.ends_with("alpha") {
            Err(RunError::NotFound)
        } else {
            ok("[]")
        }
    });
    let mut app = app_with(&ws, runner);
    assert!(text(&draw(&mut app, 100, 24)).contains(EMPTY_MESSAGE));

    app.handle_key(&key(KeyCode::Tab));
    settle(&mut app);
    assert!(text(&draw(&mut app, 100, 24)).contains(EMPTY_MESSAGE));
    assert_eq!(
        EMPTY_MESSAGE,
        "Your repository does not have PRs or your CLI is not yet configured."
    );
}

#[test]
fn enter_with_no_prs_does_nothing() {
    let (_t, ws) = workspace(&[]);
    let mut app = app_with(&ws, Arc::new(|_c, _a| ok("[]")));
    let spawner = RecordingSpawner::default();
    app.handle_key_with(&key(KeyCode::Enter), "linux", &spawner);
    assert!(spawner.calls().is_empty());
}

#[test]
fn terminal_escapes_in_titles_are_stripped() {
    let (_t, ws) = workspace(&[]);
    let hostile = r#"[{"number": 9, "title": "evil \u001b]52;c;AAAA\u0007 \u001b[2J title", "author": {"login": "mal\u001b[31mlory"}, "state": "OPEN", "isDraft": false, "url": "https://github.com/o/r/pull/9", "createdAt": "2026-11-29T00:00:00Z", "closedAt": null, "mergedAt": null, "statusCheckRollup": []}]"#;
    let runner: GhRunner = Arc::new(move |_c, _a| ok(hostile));
    let mut app = app_with(&ws, runner);
    let rendered = text(&draw(&mut app, 100, 24));
    assert!(rendered.contains("evil"));
    assert!(!rendered.contains('\u{1b}'));
    assert!(!rendered.contains('\u{7}'));
}

#[test]
fn loading_is_non_blocking_while_gh_hangs() {
    let (_t, ws) = workspace(&[]);
    let runner: GhRunner = Arc::new(|_c, _a| {
        std::thread::sleep(Duration::from_millis(400));
        ok(OPEN)
    });
    let started = Instant::now();
    let mut app = PrsApp::new(ws.clone(), runner).with_now(now());
    assert!(app.is_loading());
    assert!(text(&draw(&mut app, 100, 24)).contains("Loading pull requests…"));
    app.handle_key(&key(KeyCode::Char('o')));
    app.handle_key(&key(KeyCode::Down));
    assert!(started.elapsed() < Duration::from_millis(300));
    settle(&mut app);
    assert!(text(&draw(&mut app, 100, 24)).contains("#27"));
}

#[test]
fn escape_and_q_request_quit() {
    let (_t, ws) = workspace(&[]);
    let mut app = app_with(&ws, fixture_runner());
    assert!(!app.should_quit());
    app.handle_key(&key(KeyCode::Esc));
    assert!(app.should_quit());

    let mut app = app_with(&ws, fixture_runner());
    app.handle_key(&key(KeyCode::Char('q')));
    assert!(app.should_quit());
}

#[test]
fn reload_refetches_the_active_repo() {
    let (_t, ws) = workspace(&[]);
    let count = Arc::new(Mutex::new(0usize));
    let counter = count.clone();
    let runner: GhRunner = Arc::new(move |_c, _a| {
        *counter.lock().unwrap() += 1;
        ok(OPEN)
    });
    let mut app = app_with(&ws, runner);
    assert_eq!(*count.lock().unwrap(), 1);
    app.handle_key(&key(KeyCode::Char('r')));
    settle(&mut app);
    assert_eq!(*count.lock().unwrap(), 2);
}

#[test]
fn reload_is_ignored_while_the_tab_is_still_loading() {
    let (_t, ws) = workspace(&[]);
    let count = Arc::new(Mutex::new(0usize));
    let counter = count.clone();
    let runner: GhRunner = Arc::new(move |_c, _a| {
        *counter.lock().unwrap() += 1;
        std::thread::sleep(Duration::from_millis(200));
        ok(OPEN)
    });
    let mut app = PrsApp::new(ws, runner).with_now(now());
    for _ in 0..5 {
        app.handle_key(&key(KeyCode::Char('r')));
    }
    settle(&mut app);
    assert_eq!(*count.lock().unwrap(), 1);
}

#[test]
fn long_lists_scroll_to_keep_the_selection_visible() {
    let (_t, ws) = workspace(&[]);
    let items: Vec<String> = (1..=12)
        .map(|n| {
            format!(
                r#"{{"number": {n}, "title": "pr number {n}", "author": {{"login": "a"}}, "state": "OPEN", "isDraft": false, "url": "https://github.com/o/r/pull/{n}", "createdAt": "2026-11-29T00:00:00Z", "closedAt": null, "mergedAt": null, "statusCheckRollup": []}}"#
            )
        })
        .collect();
    let body = format!("[{}]", items.join(","));
    let runner: GhRunner = Arc::new(move |_c, _a| ok(&body));
    let mut app = app_with(&ws, runner);
    for _ in 0..10 {
        app.handle_key(&key(KeyCode::Down));
    }
    let rendered = text(&draw(&mut app, 100, 16));
    assert!(rendered.contains("pr number 11"));
    assert!(!rendered.contains("pr number 1\n"));
    assert!(app.scroll() > 0);
}

#[test]
fn open_pr_url_refuses_anything_but_a_https_pull_url() {
    let spawner = RecordingSpawner::default();
    for bad in [
        "javascript:alert(1)",
        "http://github.com/o/r/pull/1",
        "file:///etc/passwd",
        "https://github.com/o/r/issues/1",
        "https://github.com/o/r/pull/1; rm -rf /",
        "https://github.com/o/r/pull/abc",
    ] {
        assert!(
            matches!(
                open_pr_url(bad, "linux", &spawner),
                Err(LinkError::DisallowedUrl(_))
            ),
            "{bad}"
        );
    }
    assert!(spawner.calls().is_empty());
    assert!(open_pr_url("https://github.com/o/r/pull/7", "linux", &spawner).is_ok());
    assert_eq!(spawner.calls().len(), 1);
}

struct MockTmux {
    calls: Mutex<Vec<Vec<String>>>,
    windows: String,
}

impl MockTmux {
    fn new(windows: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            windows: windows.to_string(),
        })
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    fn commands(&self) -> Vec<String> {
        self.calls()
            .iter()
            .map(|argv| argv[3..].join(" "))
            .collect()
    }
}

impl TmuxRunner for MockTmux {
    fn run(&self, argv: &[String]) -> TmuxResult {
        self.calls.lock().unwrap().push(argv.to_vec());
        let joined = argv.join(" ");
        let out = if joined.contains("list-windows") {
            self.windows.clone()
        } else if joined.contains("new-window") {
            "%42\n".to_string()
        } else if joined.contains("list-panes") {
            "%1\tmain\tagent\tplanner\t1\tclaude\t0\t\t\t\t\n".to_string()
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

fn layout_for(runner: &Arc<MockTmux>) -> Layout {
    let client = TmuxClient::with_runner("tandem-test", None, runner.clone());
    let mut layout = Layout::new(&client);
    layout.self_cmd = Some(vec!["/bin/tandem".to_string()]);
    layout.workspace = Some("/work/space".to_string());
    layout
}

#[test]
fn open_prs_window_creates_a_tagged_window_once() {
    let runner = MockTmux::new("main\t0\nstash-planner-2\t0\n");
    layout_for(&runner).open_prs_window().unwrap();
    let commands = runner.commands();

    let new_window = commands
        .iter()
        .find(|c| c.starts_with("new-window"))
        .unwrap();
    assert!(new_window.contains("-t tandem -n prs"));
    assert!(new_window.ends_with("prs"));
    assert!(new_window.contains("/bin/tandem"));
    assert!(new_window.contains("TANDEM_WORKSPACE"));
    assert!(
        commands
            .iter()
            .any(|c| c == "set-option -p -t %42 @tandem_kind prs")
    );
    assert!(!commands.iter().any(|c| c.starts_with("select-window")));
}

#[test]
fn open_prs_window_only_selects_when_it_already_exists() {
    let runner = MockTmux::new("main\t0\nprs\t0\n");
    layout_for(&runner).open_prs_window().unwrap();
    let commands = runner.commands();
    assert!(commands.iter().any(|c| c == "select-window -t tandem:prs"));
    assert!(!commands.iter().any(|c| c.starts_with("new-window")));
}

#[test]
fn open_prs_window_replaces_a_dead_pane_without_respawn() {
    let runner = MockTmux::new("main\t0\nprs\t1\n");
    layout_for(&runner).open_prs_window().unwrap();
    let commands = runner.commands();
    let kill = commands
        .iter()
        .position(|c| c == "kill-pane -t tandem:prs")
        .unwrap();
    let create = commands
        .iter()
        .position(|c| c.starts_with("new-window"))
        .unwrap();
    assert!(kill < create);
    assert!(!commands.iter().any(|c| c.starts_with("respawn-pane")));
}

#[test]
fn close_prs_window_returns_to_main_then_kills_its_pane() {
    let runner = MockTmux::new("");
    layout_for(&runner).close_prs_window("%42").unwrap();
    assert_eq!(
        runner.commands(),
        vec!["select-window -t tandem:main", "kill-pane -t %42"]
    );
}

fn sidebar(runner: &Arc<MockTmux>) -> (TempDir, SidebarApp) {
    let temp = TempDir::new();
    let store = CoordStore::new(temp.path().join("coord"));
    let tmux = TmuxClient::with_runner("tandem-test", None, runner.clone());
    let app = SidebarApp::new(temp.path().to_path_buf(), store, Some(tmux));
    (temp, app)
}

#[test]
fn sidebar_appends_a_selectable_pull_requests_row() {
    let runner = MockTmux::new("main\t0\n");
    let (_t, mut app) = sidebar(&runner);
    let len = app.rows.len();
    assert_eq!(app.rows[len - 1], SidebarRow::Planning);
    assert_eq!(app.rows[len - 2], SidebarRow::PullRequests);
    assert_eq!(app.rows[len - 3], SidebarRow::Separator);
    assert!(!SidebarRow::Separator.is_selectable());
    assert!(SidebarRow::PullRequests.is_selectable());
    assert!(SidebarRow::Planning.is_selectable());
    assert_eq!(app.rows[len - 4], SidebarRow::AddAgent);

    app.handle_key(&key(KeyCode::End));
    assert_eq!(app.selected, len - 1);

    let mut term = Terminal::new(TestBackend::new(30, 12)).unwrap();
    term.draw(|f| app.render(f.area(), f.buffer_mut())).unwrap();
    let screen = text(term.backend().buffer());
    assert!(screen.contains("⇅ Pull Requests"));
    assert!(screen.contains("▤ Specs & Sprints"));
}

#[test]
fn sidebar_enter_on_pull_requests_opens_the_window_and_keeps_agent_rows() {
    let runner = MockTmux::new("main\t0\n");
    let (_t, mut app) = sidebar(&runner);
    let first_agent = app
        .rows
        .iter()
        .position(|r| matches!(r, SidebarRow::Agent { .. }));
    assert!(first_agent.is_some());

    app.handle_key(&key(KeyCode::End));
    app.handle_key(&key(KeyCode::Up));
    app.handle_key(&key(KeyCode::Enter));
    assert!(
        runner
            .commands()
            .iter()
            .any(|c| c.starts_with("new-window") && c.contains("-n prs"))
    );
}

#[test]
fn sidebar_click_on_pull_requests_opens_the_window() {
    let runner = MockTmux::new("main\t0\nprs\t0\n");
    let (_t, mut app) = sidebar(&runner);
    let row = (app.rows.len() - 1) as u16;
    app.handle_mouse(&click(2, row), ratatui::layout::Rect::new(0, 0, 30, 12));
    assert!(
        runner
            .commands()
            .iter()
            .any(|c| c == "select-window -t tandem:prs")
    );
}
