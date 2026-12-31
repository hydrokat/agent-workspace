//! The pinned question banner, `/status`, `/logs`, `/abort`, the status glyphs and
//! labels, and the token footer's two warning levels.
#![cfg(unix)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::orchestrator::merge::{Readiness, Reason};
use tandem::foundry::orchestrator::pr_status::PrStatus;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::foundry::tui::app::{ANIMATION_TICK, FoundryApp, Snapshot};
use tandem::foundry::tui::confirm_dialog::ConfirmDialog;
use tandem::foundry::tui::dashboard::{DashboardEffect, FoundryDashboard};
use tandem::foundry::tui::footer::{BudgetConfig, footer_lines};
use tandem::foundry::tui::logs_panel::LogLevel;
use tandem::foundry::tui::personas::{DEFAULT_ROLES, PersonaOverrides, assign_persona};
use tandem::foundry::tui::topbar::FoundryTab;
use tandem::planning_view::texts::TextTarget;
use tandem::ui::reader::{Editable, ReaderDoc};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn submit(app: &mut FoundryApp, text: &str) -> Vec<Action> {
    for c in text.chars() {
        app.handle_key(&key(KeyCode::Char(c)));
    }
    app.handle_key(&key(KeyCode::Enter));
    app.take_actions()
}

fn screen(app: &mut FoundryApp, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn question(id: &str, task: &str, severity: QuestionSeverity, prompt: &str) -> QuestionRecord {
    QuestionRecord {
        severity: Some(severity),
        id: id.into(),
        sprint: None,
        task: Some(task.into()),
        kind: QuestionKind::Decision,
        prompt: prompt.into(),
        options: vec!["Drop table".into(), "Keep and deprecate".into()],
        answer: None,
        kb_checked_paths: vec![],
        kb_vagueness_reason: None,
        status: QuestionStatus::Pending,
        actor: Actor {
            kind: ActorKind::Agent,
            id: "slot-1".into(),
        },
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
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

fn task(id: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: None,
        sprint: Some("s-001".into()),
        code: id.rsplit('/').next().unwrap().into(),
        title: "Greet".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 1,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: None,
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn crew(status: TaskStatus) -> Snapshot {
    let mut snapshot = Snapshot::default();
    snapshot.state.status = FactoryStatus::ExecutingSprint;
    snapshot.state.current_sprint = Some("s-001".into());
    snapshot
        .tasks
        .insert("p/t-001".into(), task("p/t-001", status));
    for index in 0..7 {
        let mut dwarf = slot(index);
        if index == 1 {
            dwarf.status = SlotStatus::Working;
            dwarf.current_task = Some("p/t-001".into());
        }
        snapshot.slots.insert(dwarf.id.clone(), dwarf);
    }
    snapshot
}

fn app_with(snapshot: Snapshot) -> FoundryApp {
    let mut app = FoundryApp::new(false);
    app.load(snapshot);
    app
}

#[test]
fn the_oldest_question_is_pinned_above_the_log_and_a_digit_answers_it() {
    let mut app = app_with(Snapshot::default());
    for q in [
        question(
            "q-1",
            "p/t-003",
            QuestionSeverity::Destructive,
            "Drop legacy sessions?",
        ),
        question(
            "q-2",
            "p/t-004",
            QuestionSeverity::Escalated,
            "Which cache?",
        ),
    ] {
        app.apply(FoundryEvent::QuestionPosted(q));
    }
    for n in 0..80 {
        app.reply(Reply::Said(format!("line {n}")));
    }

    let shown = screen(&mut app, 180, 40);
    let banner = shown
        .find("▶ Q#1 t-003 [DESTRUCTIVE] +1 more")
        .expect("banner");
    let log = shown.find("line 7").expect("log");
    assert!(banner < log, "the banner is above the log:\n{shown}");
    let top: String = shown.lines().take(8).collect::<Vec<_>>().join("\n");
    for part in [
        "Drop legacy sessions?",
        "[1] Drop table",
        "[2] Keep and deprecate",
    ] {
        assert!(top.contains(part), "{part} is pinned:\n{shown}");
    }

    app.handle_key(&key(KeyCode::Char('2')));
    assert_eq!(
        app.take_actions(),
        [Action::Answer {
            question: "q-1".into(),
            answer: "Keep and deprecate".into()
        }]
    );
}

#[test]
fn there_is_no_banner_without_a_pending_question() {
    let mut app = app_with(Snapshot::default());
    assert!(!screen(&mut app, 180, 40).contains('▶'));
}

#[test]
fn status_says_the_factory_the_slots_and_the_requests() {
    let mut snapshot = crew(TaskStatus::Coding);
    snapshot.prs.insert(
        "pr-40".into(),
        PullRequestRecord {
            id: "pr-40".into(),
            task: None,
            provider: VcsProvider::Github,
            pr_number: 40,
            url: "https://example.test/40".into(),
            head_branch: "b".into(),
            head_sha: "a".repeat(40),
            ci_status: "PASSED".into(),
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
        },
    );
    let mut app = app_with(snapshot);

    assert!(submit(&mut app, "/status").is_empty(), "nothing is changed");

    let said = app.chat_lines().join("\n");
    for part in [
        "Factory: EXECUTING_SPRINT",
        "Sprint: s-001 · 0/1 tasks done",
        "@A1",
        "working on t-001",
        "Requests: 1 open",
        "#40 CI PASSED",
    ] {
        assert!(said.contains(part), "{part} is missing:\n{said}");
    }
}

#[test]
fn logs_opens_a_slot_by_number_or_label() {
    let mut app = app_with(crew(TaskStatus::Coding));
    for (typed, slot) in [
        ("/logs 2", 2),
        ("/logs @A1", 1),
        ("/logs @P1", 4),
        ("/logs r1", 5),
    ] {
        assert_eq!(
            submit(&mut app, typed),
            [Action::Inspect { slot }],
            "{typed}"
        );
        app.handle_key(&key(KeyCode::Esc));
    }
    assert!(submit(&mut app, "/logs @R9").is_empty());
    assert!(app.chat_lines().join("\n").contains("There is no @R9"));
}

#[test]
fn abort_needs_yes_typed_and_anything_else_cancels_it() {
    let mut app = app_with(crew(TaskStatus::Coding));
    app.apply(FoundryEvent::QuestionPosted(question(
        "q-1",
        "p/t-001",
        QuestionSeverity::Critical,
        "Sure?",
    )));

    for refused in ["no", "y", "YES", "1", ""] {
        assert!(submit(&mut app, "/abort").is_empty());
        assert!(
            submit(&mut app, refused).is_empty(),
            "{refused:?} must not abort"
        );
        assert_eq!(app.chat_lines().last().unwrap(), "Abort cancelled.");
    }
    assert!(submit(&mut app, "/abort").is_empty());
    assert_eq!(submit(&mut app, "yes"), [Action::Abort]);
    assert_eq!(
        submit(&mut app, "yes"),
        [Action::Answer {
            question: "q-1".into(),
            answer: "yes".into()
        }],
        "a later yes is an ordinary reply"
    );
}

struct Desk {
    _tmp: TempDir,
    repo: Repo<FakeFoundryDb>,
    executor: Executor<FakeFoundryDb>,
}

async fn desk(status: FactoryStatus, agent: bool) -> Desk {
    let tmp = TempDir::new();
    let root = tmp.path().canonicalize().unwrap();
    tandem::foundry::store::bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(FactoryState {
        status,
        current_sprint: Some("s-001".into()),
        ..FactoryState::default()
    })
    .await
    .unwrap();
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let executor = Executor::new(repo.clone(), sync, root).with_env(Arc::new(move |name| {
        (agent && name == "TANDEM_ROLE").then(|| "orchestrator".to_string())
    }));
    Desk {
        _tmp: tmp,
        repo,
        executor,
    }
}

fn said(replies: Vec<Reply>) -> (bool, String) {
    match replies.into_iter().next().unwrap() {
        Reply::Said(text) => (true, text),
        Reply::Failed(text) => (false, text),
        other => panic!("unexpected reply {other:?}"),
    }
}

#[tokio::test]
async fn aborting_a_sprint_pauses_it_and_build_resumes_it() {
    let desk = desk(FactoryStatus::ExecutingSprint, false).await;

    let (ok, text) = said(desk.executor.execute(Action::Abort).await);
    assert!(ok, "{text}");
    assert!(text.contains("s-001 is paused"), "{text}");
    assert!(desk.repo.factory_state().await.unwrap().paused);
    assert!(
        said(desk.executor.execute(Action::Abort).await)
            .1
            .contains("already paused")
    );

    let (ok, text) = said(desk.executor.execute(Action::Build(None)).await);
    assert!(ok, "{text}");
    assert!(text.contains("s-001 resumes"), "{text}");
    let state = desk.repo.factory_state().await.unwrap();
    assert!(!state.paused);
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
}

#[tokio::test]
async fn an_agent_terminal_cannot_abort() {
    let desk = desk(FactoryStatus::ExecutingSprint, true).await;

    let (ok, text) = said(desk.executor.execute(Action::Abort).await);

    assert!(!ok && text.contains("agent"), "{text}");
    assert!(!desk.repo.factory_state().await.unwrap().paused);
}

#[tokio::test]
async fn there_is_nothing_to_abort_when_idle() {
    let desk = desk(FactoryStatus::Idle, false).await;
    assert!(
        said(desk.executor.execute(Action::Abort).await)
            .1
            .contains("nothing to abort")
    );
    assert!(!desk.repo.factory_state().await.unwrap().paused);
}

#[test]
fn a_state_stored_before_pausing_existed_is_not_paused() {
    let mut stored = serde_json::to_value(FactoryState::default()).unwrap();
    stored.as_object_mut().unwrap().remove("paused");
    let state: FactoryState = serde_json::from_value(stored).unwrap();
    assert!(!state.paused);
}

#[test]
fn the_token_bar_turns_yellow_at_80_and_red_at_95_percent() {
    let budget = BudgetConfig {
        token_limit: Some(100),
    };
    for (used, color) in [
        (79, None),
        (80, Some(Color::Yellow)),
        (94, Some(Color::Yellow)),
        (95, Some(Color::Red)),
    ] {
        let mut snapshot = Snapshot::default();
        snapshot.runs.insert(
            "r".into(),
            WorkerRunRecord {
                id: "r".into(),
                task: "t".into(),
                sprint: None,
                runner_type: RunnerType::LocalWorktree,
                external_run_id: None,
                status: "DONE".into(),
                tokens_used: used,
                cost_usd: 0.0,
                log_path: None,
                failure_kind: None,
                route: None,
                cost_source: None,
            },
        );
        let lines = footer_lines(&snapshot, &budget, 0, 120);
        assert_eq!(lines[0].style.fg, color, "{used}%");
    }
}

#[test]
fn each_dwarf_carries_its_label_and_the_glyph_of_its_work() {
    for (status, glyph, ascii) in [
        (TaskStatus::Coding, "⚒", "*"),
        (TaskStatus::InReview, "🔍", "R"),
        (TaskStatus::WaitingCi, "⏳", "C"),
    ] {
        for plain in [false, true] {
            let mut app = app_with(crew(status));
            app.set_ascii(plain);
            let shown = screen(&mut app, 200, 50);
            let line = shown
                .lines()
                .find(|l| l.contains("@A1"))
                .unwrap_or_else(|| panic!("no @A1:\n{shown}"));
            let wanted = if plain { ascii } else { glyph };
            // A wide glyph leaves a blank cell after it.
            let packed = line.replace("  ", " ");
            assert!(
                packed.contains(&format!("{wanted} @A1")),
                "{status:?} shows {wanted}: {packed}"
            );
            for label in ["@P1", "@R1"] {
                assert!(shown.contains(label), "{label}:\n{shown}");
            }
            if plain {
                for emoji in ["🧔", "⚒ ", "💤", "🔥"] {
                    // The chat pane and the room titles are not sprites or glyphs.
                    let fortress: String = shown
                        .lines()
                        .filter(|l| !l.contains('╔'))
                        .map(|l| l.chars().skip(66).collect::<String>() + "\n")
                        .skip(1)
                        .collect();
                    assert!(
                        !fortress.contains(emoji),
                        "{emoji} in ASCII mode:\n{fortress}"
                    );
                }
            }
        }
    }
}

#[test]
fn animations_tick_every_83_milliseconds() {
    assert_eq!(ANIMATION_TICK, Duration::from_millis(83));
}

fn logged(dash: &FoundryDashboard) -> Vec<(LogLevel, String)> {
    dash.logs
        .visible(&dash.repo_scope)
        .iter()
        .map(|entry| (entry.level, entry.message.clone()))
        .collect()
}

#[test]
fn what_the_settings_tab_says_is_also_in_logs() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.repo_scope = "proving-grounds".into();
    dash.active_tab = FoundryTab::Inbox;

    dash.handle_key(key(KeyCode::Char('e')));

    let notice = dash.notice.clone().expect("a notice");
    assert_eq!(notice, "Select an idea to edit.");
    assert_eq!(logged(&dash), vec![(LogLevel::Warn, notice)]);
}

#[test]
fn a_token_in_a_message_is_masked_on_screen_and_in_logs() {
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);

    dash.say(
        LogLevel::Error,
        format!("the forge said \x1b]0;x\x07{token}"),
    );

    let shown = format!("{:?} {:?}", dash.notice, logged(&dash));
    assert!(shown.contains("the forge said"), "{shown}");
    assert!(!shown.contains(token), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown}");
}

#[test]
fn an_approval_dialog_runs_only_after_confirm_and_wraps_on_a_small_screen() {
    for (width, height) in [(80, 24), (160, 45)] {
        let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
        let effect = DashboardEffect::ConfirmApprove {
            pr_id: "pr-4".into(),
            head_sha: "5216c4c0".into(),
            findings: 2,
        };
        dash.dialog = Some(ConfirmDialog::new(
            "APPROVE PR #4".into(),
            vec![format!(
                "The reviewer has 2 open finding(s). {}",
                "word ".repeat(30)
            )],
            effect.clone(),
        ));
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        dash.render(area, &mut buf);
        let shown: String = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|at| buf[at].symbol())
            .collect();
        for expected in [
            "APPROVE PR #4",
            "2 open finding(s)",
            "Type CONFIRM",
            "Esc go back",
        ] {
            assert!(
                shown.contains(expected),
                "{width}x{height}: {expected}\n{shown}"
            );
        }

        assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::None);
        for c in "CONFIRM".chars() {
            assert_eq!(
                dash.handle_key(key(KeyCode::Char(c))),
                DashboardEffect::None
            );
        }
        assert_eq!(dash.handle_key(key(KeyCode::Enter)), effect);
        assert_eq!(dash.dialog, None);
    }
}

#[test]
fn escaping_the_dialog_changes_nothing() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.dialog = Some(ConfirmDialog::new(
        "APPROVE PR #4".into(),
        vec![],
        DashboardEffect::Quit,
    ));
    for c in "CONFIRM".chars() {
        dash.handle_key(key(KeyCode::Char(c)));
    }

    assert_eq!(dash.handle_key(key(KeyCode::Esc)), DashboardEffect::None);

    assert_eq!(dash.dialog, None);
}

fn settings_screen(dash: &mut FoundryDashboard, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn auto_merge_that_is_not_confirmed_is_said_in_logs_and_settings() {
    let config = FactoryConfig {
        auto_merge: true,
        ..FactoryConfig::default()
    };
    let mut dash = FoundryDashboard::new(config, false);
    dash.active_tab = FoundryTab::Settings;
    dash.list_index = 5;
    let waiting = || Reply::AutoMerge {
        unconfirmed: true,
        held: vec![],
    };

    dash.follow(waiting());
    dash.follow(waiting());

    let warned = logged(&dash)
        .iter()
        .filter(|(level, line)| *level == LogLevel::Warn && line.contains("not confirmed"))
        .count();
    assert_eq!(warned, 1, "{:?}", logged(&dash));
    for (width, height) in [(80, 24), (160, 45)] {
        let shown = settings_screen(&mut dash, width, height);
        assert!(
            shown.contains("on, not confirmed: nothing merges"),
            "{width}x{height}\n{shown}"
        );
    }
    assert_eq!(dash.auto_merge_next(), "on", "activating it confirms it");

    dash.follow(Reply::AutoMerge {
        unconfirmed: false,
        held: vec!["PR #4 (5216c4c) was not merged automatically: the Foundry is paused.".into()],
    });

    assert!(
        logged(&dash)
            .iter()
            .any(|(_, line)| line.contains("paused"))
    );
    let shown = settings_screen(&mut dash, 160, 45);
    assert!(!shown.contains("not confirmed: nothing"), "{shown}");
    assert_eq!(dash.auto_merge_next(), "off");
}

#[test]
fn the_prs_tab_shows_what_the_forge_says_about_each_request() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.active_tab = FoundryTab::Prs;
    dash.snapshot.prs.insert(
        "pr-4".into(),
        PullRequestRecord {
            id: "pr-4".into(),
            task: None,
            provider: VcsProvider::Github,
            pr_number: 4,
            url: "https://github.com/o/r/pull/4".into(),
            head_branch: "foundry/t-001".into(),
            head_sha: "a".repeat(40),
            ci_status: "PASSED".into(),
            review_status: "APPROVED".into(),
            staging_status: "PENDING".into(),
            state: PrState::Open,
            review_rounds: 1,
            open_review_issues: Some(0),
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
        },
    );
    let status = PrStatus {
        verdict: Some(Readiness::Blocked {
            reasons: vec![Reason::Draft],
            url: "https://github.com/o/r/pull/4".into(),
        }),
        checks: vec![],
        checked_at: 0.0,
        unavailable: false,
    };

    dash.follow(Reply::PrStatuses([("pr-4".to_string(), status)].into()));

    for (width, height) in [(80, 24), (160, 45)] {
        let shown = settings_screen(&mut dash, width, height);
        assert!(shown.contains("draft"), "{width}x{height}\n{shown}");
    }
}

#[test]
fn a_dialog_over_an_open_document_takes_the_keys() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.text_opened(
        TextTarget::Sprint("s-001-demo".into()),
        Ok(ReaderDoc {
            heading: "SPRINT s-001".into(),
            title: "s-001".into(),
            body: "text".into(),
            comments: Vec::new(),
            editable: Editable::No("read only".into()),
            no_comments: None,
            save_warning: None,
            version: "1".into(),
        }),
    );
    dash.dialog = Some(ConfirmDialog::new(
        "APPROVE PR #4".into(),
        vec![],
        DashboardEffect::Quit,
    ));

    for c in "CONFIRM".chars() {
        dash.handle_key(key(KeyCode::Char(c)));
    }

    assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashboardEffect::Quit);
}
