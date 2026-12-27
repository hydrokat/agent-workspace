//! The merge-ability badges, the pull request panel with its Merge button, and the
//! Activity panel. The button only opens the `/merge` dialog.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::forge::mock::MockForge;
use tandem::foundry::forge::{Check, MergeState, Mergeable, ReviewDecision};
use tandem::foundry::orchestrator::merge::{MergeProbe, NextStep, Readiness, Reason};
use tandem::foundry::orchestrator::pr_status::{
    MAX_JOBS, PrStatus, StatusPoller, badge, tool_actions,
};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::tui::actions::{Action, Reply};
use tandem::foundry::tui::activity_panel::AgentActivity;
use tandem::foundry::tui::app::{FoundryApp, Snapshot};
use tandem::prs::gated_merge::{MergeGateEvidence, StagingGate};
use tandem::prs::{CiStatus, VcsProvider as ItemProvider};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const SECRET: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

fn pull(number: u64) -> PullRequestRecord {
    PullRequestRecord {
        id: format!("pr-{number}"),
        task: Some(format!("p-001-demo/t-{number:03}")),
        provider: VcsProvider::Github,
        pr_number: number,
        url: format!("https://github.com/o/r/pull/{number}"),
        head_branch: format!("foundry/sprint-s-001-demo/p-001-t-{number:03}"),
        head_sha: HEAD.into(),
        ci_status: "PENDING".into(),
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
    }
}

fn job(name: &str, status: CiStatus) -> Check {
    Check {
        id: name.into(),
        run_id: "run-1".into(),
        name: name.into(),
        workflow: "ci".into(),
        status,
        conclusion: None,
        failure: None,
        started_at: None,
        completed_at: None,
        url: String::new(),
    }
}

fn evidence() -> MergeGateEvidence {
    MergeGateEvidence {
        provider: ItemProvider::GitHub,
        pr_number: 42,
        head_sha: HEAD.into(),
        review_rounds: 1,
        open_review_issues: 0,
        ci_status: CiStatus::Passed,
        staging_status: StagingGate::Pending,
    }
}

fn ready() -> Readiness {
    Readiness::Ready {
        evidence: evidence(),
    }
}

fn not_ready(reasons: Vec<Reason>) -> Readiness {
    Readiness::NotReady {
        evidence: evidence(),
        reasons,
    }
}

fn blocked(reason: Reason) -> Readiness {
    Readiness::Blocked {
        reasons: vec![reason],
        url: String::new(),
    }
}

fn status(verdict: Readiness, checks: Vec<Check>) -> PrStatus {
    PrStatus {
        verdict: Some(verdict),
        checks,
        checked_at: 0.0,
        unavailable: false,
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn screen(app: &mut FoundryApp) -> String {
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..48)
        .map(|y| (0..160).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Clicks the first cell of `needle` on the screen.
fn click(app: &mut FoundryApp, needle: &str) {
    let shown = screen(app);
    let (row, line) = shown
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle} is not on screen:\n{shown}"));
    let column = line[..line.find(needle).unwrap()].chars().count();
    app.handle_mouse(&MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    });
}

/// A dashboard with requests #42 (ready) and #44 (CI failed), outside the input.
fn dashboard() -> FoundryApp {
    let mut app = FoundryApp::new(false);
    app.load(Snapshot::default());
    app.apply(FoundryEvent::PrUpdated(pull(42)));
    app.apply(FoundryEvent::PrUpdated(pull(44)));
    app.reply(Reply::PrStatuses(BTreeMap::from([
        (
            "pr-42".to_string(),
            status(ready(), vec![job("test", CiStatus::Passed)]),
        ),
        (
            "pr-44".to_string(),
            status(
                not_ready(vec![Reason::CiFailed(1)]),
                vec![job("lint", CiStatus::Failed)],
            ),
        ),
    ])));
    app.handle_key(&key(KeyCode::Esc));
    app.take_actions();
    app
}

fn check_of(pr: &str) -> Action {
    Action::CheckMerge {
        pr_id: pr.into(),
        force: false,
    }
}

#[test]
fn each_verdict_has_its_own_badge_in_words() {
    let jobs = [
        job("build", CiStatus::Passed),
        job("lint", CiStatus::Failed),
        job("test", CiStatus::Running),
    ];
    for (verdict, expected, plain) in [
        (ready(), "✔ ready", "[ok] ready"),
        (
            not_ready(vec![Reason::CiRunning]),
            "⏳ CI 2/3",
            "[..] CI 2/3",
        ),
        (
            not_ready(vec![Reason::CiFailed(1)]),
            "✖ CI lint",
            "[x] CI lint",
        ),
        (
            not_ready(vec![Reason::ReviewMissing]),
            "🔍 review",
            "[..] review",
        ),
        (
            not_ready(vec![Reason::ReviewChanges(2)]),
            "✖ changes",
            "[x] changes",
        ),
        (blocked(Reason::Conflicts), "⚠ conflicts", "[!] conflicts"),
        (blocked(Reason::Protected), "🔒 approval", "[lock] approval"),
        (blocked(Reason::Draft), "◌ draft", "[..] draft"),
        (blocked(Reason::Merged), "✔ merged", "[ok] merged"),
        (blocked(Reason::Closed), "closed", "closed"),
    ] {
        let shown = status(verdict, jobs.to_vec());
        assert_eq!(badge(&shown, false), expected);
        assert_eq!(badge(&shown, true), plain);
    }
}

#[test]
fn the_strip_shows_each_badge_and_how_many_wait_for_the_user() {
    let mut app = dashboard();

    let shown = screen(&mut app);

    assert!(shown.contains("#42[✔ ready]"), "{shown}");
    assert!(shown.contains("#44[✖ CI lint]"), "{shown}");
    assert!(shown.contains("1 to merge"), "{shown}");
}

#[test]
fn the_merge_button_only_asks_for_the_merge_check() {
    let mut by_key = dashboard();
    by_key.handle_key(&key(KeyCode::Char('p')));
    let shown = screen(&mut by_key);
    assert!(shown.contains("[ Merge ]"), "{shown}");
    assert!(shown.contains("[ Merge… ]"), "{shown}");
    assert!(shown.contains("Ready to merge"), "{shown}");
    assert!(shown.contains("checked"), "{shown}");
    by_key.handle_key(&key(KeyCode::Enter));
    assert_eq!(by_key.take_actions(), [check_of("pr-42")]);

    let mut by_letter = dashboard();
    by_letter.handle_key(&key(KeyCode::Char('p')));
    by_letter.handle_key(&key(KeyCode::Down));
    by_letter.handle_key(&key(KeyCode::Char('m')));
    assert_eq!(by_letter.take_actions(), [check_of("pr-44")]);

    let mut by_click = dashboard();
    click(&mut by_click, "#42[");
    click(&mut by_click, "[ Merge ]");
    assert_eq!(by_click.take_actions(), [check_of("pr-42")]);
}

#[test]
fn keys_and_clicks_behind_the_merge_dialog_do_nothing() {
    let mut app = dashboard();
    app.handle_key(&key(KeyCode::Char('p')));
    app.handle_key(&key(KeyCode::Enter));
    app.take_actions();
    app.reply(Reply::MergeChecked {
        pr_id: "pr-42".into(),
        readiness: ready(),
        force: false,
        note: None,
    });
    screen(&mut app);

    for x in 0..160 {
        for y in 0..48 {
            app.handle_mouse(&MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            });
        }
    }
    app.handle_key(&key(KeyCode::Char('m')));

    assert!(app.take_actions().is_empty());
    assert!(app.merge_dialog().is_some());
}

#[test]
fn activity_shows_what_agents_ci_and_the_host_are_doing() {
    let mut app = dashboard();
    app.handle_key(&key(KeyCode::Char('a')));
    assert_eq!(app.take_actions(), [Action::Activity]);
    let shown = screen(&mut app);
    assert!(shown.contains("No agent is running."), "{shown}");
    assert!(shown.contains("No host actions yet."), "{shown}");

    app.reply(Reply::Activity {
        agents: vec![
            AgentActivity {
                slot: 1,
                role: "coder".into(),
                task: "p-001-demo/t-001".into(),
                seconds: 75,
                actions: vec!["Read src/api.rs".into(), "Bash cargo test".into()],
                ended: false,
            },
            AgentActivity {
                slot: 0,
                role: String::new(),
                task: String::new(),
                seconds: 390,
                actions: Vec::new(),
                ended: true,
            },
        ],
        host: vec!["forge.push_branch p-001-demo/t-001".into()],
    });
    let shown = screen(&mut app);

    for expected in [
        "ended · planner · 6m 30s",
        "slot 1",
        "coder",
        "p-001-demo/t-001",
        "1m 15s",
        "Bash cargo test",
        "lint",
        "failed",
        "[ Fix it ]",
        "[ Re-run ]",
        "forge.push_branch",
    ] {
        assert!(shown.contains(expected), "{expected}:\n{shown}");
    }
    click(&mut app, "[ Fix it ]");
    assert!(
        !screen(&mut app).contains("[ Re-run ]"),
        "the chat is shown"
    );
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&key(KeyCode::Char('a')));
    click(&mut app, "[ Re-run ]");
    let step = |step| Action::MergeStep {
        pr_id: "pr-44".into(),
        step,
    };
    assert_eq!(
        app.take_actions(),
        [
            step(NextStep::FixIt),
            Action::Activity,
            step(NextStep::RerunCi)
        ]
    );
}

#[test]
fn typed_commands_open_the_panels_and_letters_in_the_input_do_not() {
    let mut app = FoundryApp::new(false);
    app.load(Snapshot::default());
    for c in "/prs".chars() {
        app.handle_key(&key(KeyCode::Char(c)));
    }
    app.handle_key(&key(KeyCode::Enter));
    assert!(screen(&mut app).contains("No pull requests yet."));
    app.handle_key(&key(KeyCode::Esc));
    for c in "/activity".chars() {
        app.handle_key(&key(KeyCode::Char(c)));
    }
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.take_actions(), [Action::Activity]);
}

#[test]
fn a_log_line_becomes_a_short_redacted_action_with_no_escapes() {
    let tool = |name: &str, input: serde_json::Value| {
        let message = serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": name, "input": input}
        ]}});
        serde_json::json!({"at": 1.0, "stream": "stdout", "text": message.to_string()}).to_string()
    };
    let mut lines = vec![
        "not json".to_string(),
        tool(
            "Bash",
            serde_json::json!({"command": format!("curl -H {SECRET}")}),
        ),
        tool(
            "Edit",
            serde_json::json!({"file_path": "src/\u{1b}[2Japi.rs"}),
        ),
        tool("Grep", serde_json::json!({"pattern": "x".repeat(500)})),
    ];
    let shown = tool_actions(&lines);
    assert_eq!(shown.len(), 3, "{shown:?}");
    assert!(shown[0].starts_with("Bash curl"), "{shown:?}");
    assert!(!shown[0].contains(SECRET), "{shown:?}");
    assert!(!shown[1].contains('\u{1b}'), "{shown:?}");
    assert!(shown[2].chars().count() <= 165, "{shown:?}");

    lines.extend((0..80).map(|n| tool("Read", serde_json::json!({"path": format!("f{n}")}))));
    let shown = tool_actions(&lines);
    assert_eq!(shown.len(), 50);
    assert_eq!(shown.last().unwrap(), "Read f79");
}

#[tokio::test]
async fn the_status_poller_judges_open_requests_and_backs_off_a_failing_forge() {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    repo.put(pull(42)).await.unwrap();
    let mut merged = pull(43);
    merged.state = PrState::Merged;
    repo.put(merged).await.unwrap();
    let forge = Arc::new(MockForge::new());
    forge.set_merge_state(
        42,
        MergeState {
            open: true,
            draft: false,
            mergeable: Mergeable::Yes,
            blocked: false,
            review: ReviewDecision::None,
            head_sha: HEAD.into(),
        },
    );
    let many = (0..30)
        .map(|n| job(&format!("job-{n}"), CiStatus::Passed))
        .collect();
    forge.set_checks(HEAD, many);
    let probe: Arc<dyn MergeProbe> = forge.clone();
    let mut poller = StatusPoller::new(repo.clone());

    let seen = poller.poll(&|_| Some(probe.clone())).await;
    assert_eq!(seen["pr-42"].checks.len(), MAX_JOBS);
    assert!(seen["pr-42"].verdict.is_some());
    assert!(!seen["pr-42"].unavailable);
    assert_eq!(badge(&seen["pr-43"], false), "✔ merged");
    assert!(forge.merge_calls().is_empty());

    let silent: Arc<dyn MergeProbe> = Arc::new(MockForge::new());
    let failed = poller.poll(&|_| Some(silent.clone())).await;
    assert!(failed["pr-42"].unavailable, "the last answer is kept");
    assert!(failed["pr-42"].verdict.is_some());
    let skipped = poller.poll(&|_| Some(probe.clone())).await;
    assert!(skipped["pr-42"].unavailable, "one poll is skipped");
    let again = poller.poll(&|_| Some(probe.clone())).await;
    assert!(!again["pr-42"].unavailable);
}

#[test]
fn a_ready_card_carries_a_merge_button_and_the_ci_room_opens_activity() {
    let mut app = dashboard();
    let card = |id: &str, kind, payload| {
        FoundryEvent::AgentMessageReceived(AgentMessageRecord {
            id: id.into(),
            from_slot: None,
            to_slot: 0,
            sprint: None,
            task: None,
            kind,
            payload,
            status: MessageStatus::Unread,
            created_at: 1.0,
        })
    };
    app.apply(card(
        "card-1",
        MessageKind::StatusNote,
        serde_json::json!({"text": "[READY TO MERGE] PR #42 t-002 Guard · /merge 42"}),
    ));
    app.apply(card(
        "card-2",
        MessageKind::PrReady,
        serde_json::json!({"text": "Ready to merge: t-004 Docs (#44).", "number": 44}),
    ));
    assert!(screen(&mut app).contains("Ready to merge: t-004"));

    click(&mut app, "[ Merge ] #44");
    assert_eq!(app.take_actions(), [check_of("pr-44")]);
    app.reply(Reply::MergeCheckFailed {
        pr_id: "pr-44".into(),
        error: "no forge".into(),
    });
    click(&mut app, "[ Merge ]");
    assert_eq!(app.take_actions(), [check_of("pr-42")]);

    click(&mut app, "ANVIL");
    assert_eq!(app.take_actions(), [Action::Activity]);
}

#[test]
fn a_narrow_window_shows_one_section_and_a_tiny_one_asks_for_room() {
    let mut app = dashboard();
    app.handle_key(&key(KeyCode::Char('a')));
    let draw = |app: &mut FoundryApp, width, height| {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        app.render(area, &mut buf);
        buf.content.iter().map(|c| c.symbol()).collect::<String>()
    };

    let agents = draw(&mut app, 80, 30);
    assert!(agents.contains("No agent is running."), "{agents}");
    assert!(!agents.contains("[ Fix it ]"), "{agents}");

    app.handle_key(&key(KeyCode::Tab));
    let ci = draw(&mut app, 80, 30);
    assert!(ci.contains("[ Fix it ]"), "{ci}");
    assert!(!ci.contains("No agent is running."), "{ci}");

    let tiny = draw(&mut app, 30, 8);
    assert!(tiny.contains("Enlarge the window"), "{tiny}");
}

#[test]
fn a_click_behind_a_panel_does_nothing() {
    let mut app = dashboard();
    screen(&mut app);
    app.handle_key(&key(KeyCode::Char('p')));
    screen(&mut app);

    for x in 0..160 {
        app.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: 47,
            modifiers: KeyModifiers::NONE,
        });
    }

    assert!(app.take_actions().is_empty());
}

#[test]
fn a_ci_job_name_cannot_leak_a_token_or_move_the_cursor() {
    let shown = status(
        not_ready(vec![Reason::CiFailed(1)]),
        vec![job(&format!("\u{1b}[2J{SECRET}"), CiStatus::Failed)],
    );

    let text = badge(&shown, false);

    assert!(!text.contains(SECRET) && !text.contains('\u{1b}'), "{text}");
}
