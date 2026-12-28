#![cfg(unix)]

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::Runtime;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::foundry::tui::app::{FoundryApp, Snapshot};
use tandem::foundry::tui::footer::{
    BudgetConfig, footer_lines, is_quota_warning, strip_line, thousands,
};
use tandem::foundry::tui::inspect_overlay::{InspectError, parse_slot, read_tail};
use tandem::foundry::tui::personas::{DEFAULT_ROLES, PersonaOverrides, assign_persona};

fn task(id: &str, sprint: &str, done: u32, total: u32, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: None,
        sprint: Some(sprint.into()),
        code: "t-001".into(),
        title: "T".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status,
        objectives_done: done,
        objectives_total: total,
        progress_pct: 0.0,
        worktree_path: (status == TaskStatus::Coding).then(|| format!("/w/{id}")),
        branch_name: None,
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn run(id: &str, task: &str, sprint: &str, tokens: u64, cost: f64) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        task: task.into(),
        sprint: Some(sprint.into()),
        runner_type: RunnerType::LocalWorktree,
        external_run_id: None,
        status: "DONE".into(),
        tokens_used: tokens,
        cost_usd: cost,
        log_path: None,
        failure_kind: None,
        route: None,
        cost_source: None,
    }
}

fn pull(number: u64, provider: VcsProvider, ci: &str, state: PrState) -> PullRequestRecord {
    PullRequestRecord {
        id: format!("pr-{number}"),
        task: Some(format!("task-{number}")),
        provider,
        pr_number: number,
        url: format!("https://example.test/{number}"),
        head_branch: "b".into(),
        head_sha: "a".repeat(40),
        ci_status: ci.into(),
        review_status: "PENDING".into(),
        staging_status: "PENDING".into(),
        state,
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

fn slot(index: u32) -> AgentSlot {
    assign_persona(
        index,
        DEFAULT_ROLES[index as usize],
        &PersonaOverrides::default(),
    )
    .new_slot(index)
}

fn busy_snapshot() -> Snapshot {
    let mut s = Snapshot::default();
    s.state.current_sprint = Some("s-001".into());
    for t in [
        task("a", "s-001", 3, 4, TaskStatus::Coding),
        task("b", "s-001", 4, 4, TaskStatus::PrOpen),
        task("c", "s-000", 0, 8, TaskStatus::Queued),
    ] {
        s.tasks.insert(t.id.clone(), t);
    }
    for r in [
        run("r1", "a", "s-001", 148_200, 1.30),
        run("r2", "c", "s-000", 263_800, 2.00),
    ] {
        s.runs.insert(r.id.clone(), r);
    }
    for p in [
        pull(40, VcsProvider::Github, "PASSED", PrState::Open),
        pull(42, VcsProvider::Github, "PENDING", PrState::Open),
        pull(43, VcsProvider::Github, "FAILED", PrState::Open),
        pull(18, VcsProvider::Gitlab, "PENDING", PrState::Open),
        pull(7, VcsProvider::Github, "PASSED", PrState::Merged),
    ] {
        s.prs.insert(p.id.clone(), p);
    }
    s.questions.insert(
        "q".into(),
        QuestionRecord {
            severity: None,
            id: "q".into(),
            sprint: None,
            task: Some("task-18".into()),
            kind: QuestionKind::CiRunnerIssue,
            prompt: "runner".into(),
            options: vec![],
            answer: None,
            kb_checked_paths: vec![],
            kb_vagueness_reason: None,
            status: QuestionStatus::Pending,
            actor: Actor {
                kind: ActorKind::System,
                id: "poller".into(),
            },
            progress_pct: 0,
            resolved_at: None,
            repo_id: None,
            room_id: None,
            priority: None,
        },
    );
    for i in [0, 1, 2] {
        let mut dwarf = slot(i);
        dwarf.status = if i == 2 {
            SlotStatus::TerminatedQuarters
        } else {
            SlotStatus::Working
        };
        s.slots.insert(dwarf.id.clone(), dwarf);
    }
    s
}

fn limit(token_limit: u64) -> BudgetConfig {
    BudgetConfig {
        token_limit: Some(token_limit),
    }
}

fn screen(app: &mut FoundryApp, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..height)
        .map(|y| {
            let mut skip = 0;
            (0..width)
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

fn key(app: &mut FoundryApp, code: KeyCode) {
    app.handle_key(&KeyEvent::new(code, KeyModifiers::NONE));
}

fn typed(app: &mut FoundryApp, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
    key(app, KeyCode::Enter);
}

#[test]
fn the_quota_warning_starts_at_exactly_eighty_percent() {
    assert!(!is_quota_warning(399_999, 500_000));
    assert!(is_quota_warning(400_000, 500_000));
    assert!(is_quota_warning(600_000, 500_000));
    assert!(!is_quota_warning(0, 500_000));
    assert!(!is_quota_warning(10, 0), "no limit, no warning");
    assert!(is_quota_warning(u64::MAX, u64::MAX));
    assert_eq!(thousands(1_234_567), "1,234,567");
    assert_eq!(thousands(0), "0");
}

#[test]
fn the_footer_shows_the_bar_the_warning_and_the_cost() {
    let snapshot = busy_snapshot();
    let lines = footer_lines(&snapshot, &limit(500_000), 148_200, 100);
    assert!(
        lines[0].text.contains("TOKENS: 412,000 / 500,000"),
        "{}",
        lines[0].text
    );
    assert!(lines[0].text.contains("82.4%"), "{}", lines[0].text);
    assert!(lines[0].text.contains("⚠ QUOTA ≥80%"), "{}", lines[0].text);
    assert!(lines[0].text.contains('█') && lines[0].text.contains('░'));
    for part in [
        "Sprint: 148.2k",
        "Session: 263.8k",
        "Active: 2",
        "Quarters: 1 (0 tok)",
        "$3.30",
    ] {
        assert!(lines[1].text.contains(part), "{part}: {}", lines[1].text);
    }

    let calm = footer_lines(&snapshot, &limit(1_000_000), 0, 100);
    assert!(!calm[0].text.contains('⚠'), "{}", calm[0].text);
    let over = footer_lines(&snapshot, &limit(100_000), 0, 100);
    assert!(over[0].text.contains("⚠ OVER BUDGET"), "{}", over[0].text);
    assert!(over[0].text.contains("412.0%"), "{}", over[0].text);
    let unset = footer_lines(&snapshot, &BudgetConfig::default(), 0, 100);
    assert!(unset[0].text.contains("no limit set"), "{}", unset[0].text);

    let empty = footer_lines(&Snapshot::default(), &limit(500_000), 0, 100);
    assert!(empty[0].text.contains("0 / 500,000"), "{}", empty[0].text);
    assert!(empty[1].text.contains("$0.00"), "{}", empty[1].text);

    let narrow = footer_lines(&snapshot, &limit(500_000), 0, 40);
    assert!(narrow[0].text.contains("82.4%") && narrow[0].text.contains('⚠'));
    assert!(
        unicode_width::UnicodeWidthStr::width(narrow[0].text.as_str()) <= 40,
        "{}",
        narrow[0].text
    );
}

#[test]
fn a_bad_token_limit_file_is_refused() {
    assert_eq!(
        BudgetConfig::parse("token_limit = 500000\n").unwrap(),
        limit(500_000)
    );
    assert!(BudgetConfig::parse("token_limit = -1").is_err());
    assert!(BudgetConfig::parse("token_limit = \"lots\"").is_err());
    assert!(BudgetConfig::parse("command = \"sh\"").is_err());
}

#[test]
fn the_strip_lists_github_and_gitlab_requests_with_their_state() {
    let line = strip_line(&busy_snapshot(), 120);
    for part in [
        "#40[✔]",
        "#42[⏳CI]",
        "#43[✖CI]",
        "!18[⏸Runner]",
        "#7[merged]",
        "Worktrees: 1",
        "1/2 · 87%",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert_eq!(strip_line(&busy_snapshot(), 60), "PRs:5 WT:1 87%");
    let empty = strip_line(&Snapshot::default(), 120);
    assert!(empty.contains("PRs/MRs: none"), "{empty}");
}

#[test]
fn a_ticked_checkbox_moves_the_progress_at_once() {
    let mut app = FoundryApp::new(true);
    app.load(busy_snapshot());
    assert!(screen(&mut app, 180, 40).contains("1/2 · 87%"));

    let ticked = task("a", "s-001", 4, 4, TaskStatus::PrOpen);
    app.apply(FoundryEvent::TaskUpdated(ticked));
    let shown = screen(&mut app, 180, 40);
    assert!(shown.contains("2/2 · 100%"), "{shown}");
}

#[test]
fn inspect_slot_path_traversal_rejected() {
    for bad in ["../../etc/passwd", "1/../2", "-1", "1.5", "", "99999999999"] {
        assert!(parse_slot(bad).is_err(), "{bad}");
    }
    assert_eq!(parse_slot("@A3").unwrap(), 3);
    let mut app = FoundryApp::new(true);
    app.load(busy_snapshot());
    typed(&mut app, "/inspect ../../etc/passwd");
    assert!(app.take_actions().is_empty());
    assert!(app.inspect().is_none());

    let tmp = TempDir::new();
    let logs = tmp.path().join(".factory/logs");
    fs::create_dir_all(&logs).unwrap();
    let outside = tmp.path().join("secret.txt");
    fs::write(&outside, "{\"at\":1,\"line\":\"nope\"}\n").unwrap();
    for bad in [
        outside.clone(),
        logs.join("../../secret.txt"),
        PathBuf::from("/etc/passwd"),
    ] {
        assert!(
            matches!(read_tail(&logs, &bad), Err(InspectError::Outside)),
            "{bad:?}"
        );
    }
    let link = logs.join("run-link.jsonl");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(read_tail(&logs, &link).is_err());
}

#[test]
fn inspect_overlay_redacts_secrets_and_strips_ansi() {
    let tmp = TempDir::new();
    let logs = tmp.path().join(".factory/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("run-1.jsonl");
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let mut text = serde_json::json!({
        "at": 1.0,
        "line": format!("text: \u{1b}[31mred\u{1b}[0m token={secret}\nsecond"),
    })
    .to_string();
    text.push_str("\nnot json \u{1b}]0;title\u{7}\n");
    fs::write(&path, text).unwrap();

    let lines = read_tail(&logs, &path).unwrap();
    let shown = lines.join("\n");
    assert!(!shown.contains(&secret), "{shown}");
    assert!(
        !shown.contains('\u{1b}') && !shown.contains('\u{7}'),
        "{shown}"
    );
    assert!(shown.contains("red") && shown.contains("second"), "{shown}");
    assert!(shown.contains("not json"), "{shown}");
}

#[test]
fn a_long_log_is_cut_to_its_tail() {
    let tmp = TempDir::new();
    let logs = tmp.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("run-2.jsonl");
    let text: String = (0..5000)
        .map(|n| {
            format!(
                "{{\"at\":{n},\"line\":\"entry {n} {}\"}}\n",
                "x".repeat(100)
            )
        })
        .collect();
    fs::write(&path, text).unwrap();

    let lines = read_tail(&logs, &path).unwrap();
    assert!(lines.len() <= 501, "{}", lines.len());
    assert!(lines[0].contains("earlier lines"), "{}", lines[0]);
    assert!(lines.last().unwrap().contains("entry 4999"));
}

#[test]
fn the_overlay_opens_scrolls_follows_the_tail_and_closes() {
    let mut app = FoundryApp::new(true);
    app.load(busy_snapshot());
    typed(&mut app, "/inspect @A1");
    assert_eq!(app.take_actions(), [Action::Inspect { slot: 1 }]);
    let shown = screen(&mut app, 120, 30);
    assert!(
        shown.contains("LOG — slot 1") && shown.contains("Reading"),
        "{shown}"
    );

    let lines: Vec<String> = (0..100).map(|n| format!("entry {n:03}")).collect();
    app.reply(Reply::Log { slot: 1, lines });
    let shown = screen(&mut app, 120, 30);
    assert!(
        shown.contains("entry 099") && !shown.contains("entry 010"),
        "{shown}"
    );

    for _ in 0..10 {
        key(&mut app, KeyCode::PageUp);
    }
    assert!(screen(&mut app, 120, 30).contains("entry 000"));
    key(&mut app, KeyCode::End);
    assert!(screen(&mut app, 120, 30).contains("entry 099"));

    let mut asked = 0;
    for _ in 0..30 {
        app.tick();
        asked += app.take_actions().len();
    }
    assert!((1..=3).contains(&asked), "about once a second: {asked}");

    key(&mut app, KeyCode::Char('q'));
    assert!(!app.should_quit(), "q does not leave from the overlay");
    key(&mut app, KeyCode::Esc);
    assert!(app.inspect().is_none());
    app.reply(Reply::Log {
        slot: 1,
        lines: vec!["late".into()],
    });
    assert!(!screen(&mut app, 120, 30).contains("LOG — slot"));
}

#[test]
fn clicking_a_dwarf_opens_its_log() {
    let mut app = FoundryApp::new(true);
    app.load(busy_snapshot());
    let shown = screen(&mut app, 180, 52);
    let (row, column) = shown
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.find("Urist")
                .map(|at| (row, line[..at].chars().count()))
        })
        .unwrap();
    app.handle_mouse(&MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.take_actions(), [Action::Inspect { slot: 1 }]);
    assert!(app.inspect().is_some());
}

#[tokio::test]
async fn a_slots_log_is_found_through_its_task() {
    let tmp = TempDir::new();
    let logs = tmp.path().join(".factory/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("run-9.jsonl");
    fs::write(&path, "{\"at\":1,\"line\":\"hammering\"}\n").unwrap();

    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), tmp.path()));
    let mut dwarf = slot(1);
    dwarf.current_task = Some("a".into());
    repo.put(dwarf).await.unwrap();
    let mut record = run("run-9", "a", "s-001", 0, 0.0);
    record.log_path = Some(path.display().to_string());
    repo.put(record).await.unwrap();
    let executor =
        Executor::new(repo.clone(), sync, tmp.path().to_path_buf()).with_env(Arc::new(|_| None));

    let Some(Reply::Log { lines, .. }) = executor.execute(Action::Inspect { slot: 1 }).await.pop()
    else {
        panic!("not a log");
    };
    assert!(lines.iter().any(|l| l.contains("hammering")), "{lines:?}");
    for slot in [2, 77] {
        let Some(Reply::Log { lines, .. }) = executor.execute(Action::Inspect { slot }).await.pop()
        else {
            panic!("not a log");
        };
        assert_eq!(lines.len(), 1, "{lines:?}");
    }
    let audit: Vec<AuditRecord> = repo.list().await.unwrap();
    assert!(audit.is_empty(), "reading a log changes nothing: {audit:?}");

    let agent = executor.with_env(Arc::new(|name| {
        (name == "TANDEM_ROLE").then(|| "implementer".to_string())
    }));
    let Some(Reply::Log { lines, .. }) = agent.execute(Action::Inspect { slot: 1 }).await.pop()
    else {
        panic!("not a log");
    };
    assert!(!lines.iter().any(|l| l.contains("hammering")), "{lines:?}");
}

fn short_root(tag: &str) -> PathBuf {
    // A Unix socket path has a small length limit.
    PathBuf::from("/tmp").join(format!("{tag}-{}", &uuid::Uuid::new_v4().to_string()[..8]))
}

#[tokio::test]
async fn the_budget_comes_from_the_config_file_seeded_once_from_budget_toml() {
    let root = short_root("fb");
    let factory = root.join(".factory");
    fs::create_dir_all(&factory).unwrap();
    fs::write(factory.join("budget.toml"), "token_limit = 1000\n").unwrap();
    let runtime = Runtime::start(&root).await.unwrap();
    assert_eq!(runtime.budget(), limit(1000));
    assert_eq!(runtime.config().token_budget, 1000);
    let written = fs::read_to_string(factory.join("config.toml")).unwrap();
    assert!(written.contains("token_budget = 1000"), "{written}");
    runtime.shutdown().await;

    fs::write(factory.join("budget.toml"), "token_limit = 5\n").unwrap();
    let runtime = Runtime::start(&root).await.unwrap();
    assert_eq!(
        runtime.budget(),
        limit(1000),
        "the config file wins after the first start"
    );
    runtime.shutdown().await;
    let _ = fs::remove_dir_all(&root);

    let fresh = short_root("fc");
    let runtime = Runtime::start(&fresh).await.unwrap();
    assert_eq!(runtime.budget(), limit(500_000));
    runtime.shutdown().await;
    let _ = fs::remove_dir_all(&fresh);
}

#[tokio::test]
async fn a_symlinked_or_invalid_config_stops_the_dashboard_with_a_named_error() {
    let root = short_root("fs");
    let factory = root.join(".factory");
    fs::create_dir_all(&factory).unwrap();
    fs::write(root.join("elsewhere.toml"), "max_workers = 16\n").unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere.toml"), factory.join("config.toml")).unwrap();
    let error = Runtime::start(&root)
        .await
        .err()
        .expect("a symlink is refused");
    assert!(error.to_string().contains("symlink"), "{error}");

    fs::remove_file(factory.join("config.toml")).unwrap();
    fs::write(factory.join("config.toml"), "max_workers = 99\n").unwrap();
    let error = Runtime::start(&root)
        .await
        .err()
        .expect("out of range is refused");
    assert!(error.to_string().contains("max_workers"), "{error}");
    let _ = fs::remove_dir_all(&root);
}
