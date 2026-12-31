#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use common::TempDir;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use tandem::foundry::orchestrator::preempt::ORCHESTRATOR_SLOT;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::{Repo, sha256_hex};
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::foundry::tui::app::{Focus, FoundryApp, Snapshot};
use tandem::foundry::tui::chat_pane::{SlashCommand, parse_command};
use tandem::foundry::tui::personas::{DEFAULT_ROLES, PersonaOverrides, assign_persona};
use tandem::prs::gated_merge::{ForceMergeAck, MergeGate, MergeGateEvidence, StagingGate};
use tandem::prs::{CiStatus, CliRun, CliRunner, VcsProvider as ItemProvider};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn type_text(app: &mut FoundryApp, text: &str) {
    for c in text.chars() {
        app.handle_key(&key(KeyCode::Char(c)));
    }
}

fn submit(app: &mut FoundryApp, text: &str) -> Vec<Action> {
    type_text(app, text);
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

fn app() -> FoundryApp {
    let mut app = FoundryApp::new(false);
    app.load(Snapshot::default());
    app
}

fn question(id: &str, kind: QuestionKind, prompt: &str, options: &[&str]) -> QuestionRecord {
    QuestionRecord {
        severity: None,
        id: id.into(),
        sprint: None,
        task: None,
        kind,
        prompt: prompt.into(),
        options: options.iter().map(|o| o.to_string()).collect(),
        answer: None,
        kb_checked_paths: vec!["knowledgebase/a.md".into(), "knowledgebase/b.md".into()],
        kb_vagueness_reason: Some("two limits disagree".into()),
        status: QuestionStatus::Pending,
        actor: Actor {
            kind: ActorKind::Agent,
            id: "Doren".into(),
        },
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    }
}

fn ask(app: &mut FoundryApp, record: QuestionRecord) {
    app.apply(FoundryEvent::QuestionPosted(record));
}

fn pull(id: &str, number: u64, provider: VcsProvider) -> PullRequestRecord {
    PullRequestRecord {
        id: id.into(),
        task: None,
        provider,
        pr_number: number,
        url: "https://github.com/o/r/pull/42".into(),
        head_branch: "foundry/sprint-s-001-t-001".into(),
        head_sha: HEAD.into(),
        ci_status: "FAILED".into(),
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

fn evidence() -> MergeGateEvidence {
    MergeGateEvidence {
        provider: ItemProvider::GitHub,
        pr_number: 42,
        head_sha: HEAD.into(),
        review_rounds: 1,
        open_review_issues: 0,
        ci_status: CiStatus::Failed,
        staging_status: StagingGate::Pending,
    }
}

#[test]
fn an_empty_chat_welcomes_and_lists_the_slash_commands() {
    let shown = screen(&mut app(), 160, 48);
    for hint in [
        "/plan",
        "/build",
        "/hotfix",
        "/merge",
        "/force-merge",
        "/inspect",
    ] {
        assert!(shown.contains(hint), "{hint}: {shown}");
    }
}

#[test]
fn slash_commands_parse_and_refuse_what_they_cannot_read() {
    use SlashCommand as C;
    let ok = |text: &str| parse_command(text).unwrap();
    assert_eq!(ok("/plan"), C::Plan(None));
    assert_eq!(ok("/plan p-001-demo"), C::Plan(Some("p-001-demo".into())));
    assert_eq!(ok("/build s-001"), C::Build(Some("s-001".into())));
    assert_eq!(
        ok("/hotfix  fix the auth leak "),
        C::Hotfix("fix the auth leak".into())
    );
    assert_eq!(
        ok("/force-merge 42"),
        C::Merge {
            provider: None,
            number: 42,
            force: true
        }
    );
    assert_eq!(
        ok("/force-merge !18"),
        C::Merge {
            provider: Some(VcsProvider::Gitlab),
            number: 18,
            force: true
        }
    );
    assert_eq!(
        ok("/force-merge #7"),
        C::Merge {
            provider: Some(VcsProvider::Github),
            number: 7,
            force: true
        }
    );
    assert_eq!(
        ok("/merge #7"),
        C::Merge {
            provider: Some(VcsProvider::Github),
            number: 7,
            force: false
        }
    );
    assert_eq!(ok("/inspect 3"), C::Inspect(3));
    assert_eq!(ok("/inspect @A3"), C::Inspect(3));
    assert_eq!(ok("/wake urist"), C::Wake("urist".into()));
    assert_eq!(ok("/dismiss @A2"), C::Dismiss("@A2".into()));

    for bad in [
        "/hotfix",
        "/force-merge",
        "/force-merge x",
        "/force-merge -1",
        "/merge",
        "/merge #0",
        "/merge #4x",
        "/inspect ../../etc/passwd",
        "/wake",
        "/nope",
    ] {
        let error = parse_command(bad).unwrap_err();
        assert!(!error.is_empty(), "{bad}");
    }
    assert!(parse_command("/nope").unwrap_err().contains("/merge"));
}

#[test]
fn a_question_card_shows_its_kind_why_it_was_escalated_and_numbered_replies() {
    let mut app = app();
    ask(
        &mut app,
        question(
            "q-1",
            QuestionKind::ReviewAmbiguity,
            "Two valid fixes for the rate limiter",
            &["Redis sliding window", "In-memory bucket"],
        ),
    );
    let shown = screen(&mut app, 180, 48);
    for part in [
        "[REVIEW AMBIGUITY]",
        "Q#1",
        "Doren",
        "Two valid fixes",
        "2 docs",
        "two limits disagree",
        "[1] Redis sliding window",
        "[2] In-memory bucket",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }

    ask(
        &mut app,
        question("q-2", QuestionKind::CiRunnerIssue, "Runner offline", &[]),
    );
    ask(
        &mut app,
        question("q-3", QuestionKind::Decision, "Which port?", &[]),
    );
    let shown = screen(&mut app, 180, 48);
    assert!(
        shown.contains("[CI RUNNER ISSUE]") && shown.contains("Q#2"),
        "{shown}"
    );
    assert!(
        shown.contains("[DECISION]") && shown.contains("Q#3"),
        "{shown}"
    );
}

#[test]
fn a_digit_answers_the_oldest_card_at_once() {
    let mut app = app();
    ask(
        &mut app,
        question("q-1", QuestionKind::Decision, "A?", &["yes", "no"]),
    );
    app.handle_key(&key(KeyCode::Char('2')));
    assert_eq!(
        app.take_actions(),
        [Action::Answer {
            question: "q-1".into(),
            answer: "no".into()
        }]
    );
}

#[test]
fn the_card_a_digit_answers_stays_on_screen_when_others_wait() {
    let mut app = app();
    for n in 1..=4 {
        ask(
            &mut app,
            question(
                &format!("q-{n}"),
                QuestionKind::Decision,
                &format!("Question number {n}?"),
                &["yes", "no"],
            ),
        );
    }
    let shown = screen(&mut app, 180, 20);
    assert!(shown.contains("Question number 1?"), "{shown}");
}

#[test]
fn a_click_behind_the_force_merge_dialog_does_nothing() {
    let mut app = app();
    let shown = screen(&mut app, 90, 30);
    let row = shown
        .lines()
        .position(|line| line.contains("[2: Fortress]"))
        .unwrap();
    let line = shown.lines().nth(row).unwrap();
    let column = line[..line.find("2: Fortress").unwrap()].chars().count();
    app.reply(Reply::ConfirmForceMerge {
        pr_id: "gh-42".into(),
        evidence: evidence(),
    });
    screen(&mut app, 90, 30);
    let tab = app.tab();

    app.handle_mouse(&MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    });

    assert_eq!(app.tab(), tab);
    assert!(app.modal().is_some());
}

#[test]
fn free_text_answers_the_card_on_enter_and_digits_inside_it_stay_text() {
    let mut app = app();
    ask(
        &mut app,
        question("q-1", QuestionKind::Decision, "How many?", &["one", "two"]),
    );
    let actions = submit(&mut app, "use 2 workers");
    assert_eq!(
        actions,
        [Action::Answer {
            question: "q-1".into(),
            answer: "use 2 workers".into()
        }]
    );
}

#[test]
fn an_answered_card_leaves_and_the_next_one_takes_its_place() {
    let mut app = app();
    ask(
        &mut app,
        question("q-1", QuestionKind::Decision, "First?", &["a"]),
    );
    ask(
        &mut app,
        question("q-2", QuestionKind::Decision, "Second?", &["b"]),
    );
    let mut answered = question("q-1", QuestionKind::Decision, "First?", &["a"]);
    answered.status = QuestionStatus::Answered;
    app.apply(FoundryEvent::QuestionAnswered(answered));

    assert!(!screen(&mut app, 180, 48).contains("First?"));
    app.handle_key(&key(KeyCode::Char('1')));
    assert_eq!(
        app.take_actions(),
        [Action::Answer {
            question: "q-2".into(),
            answer: "b".into()
        }]
    );
}

#[test]
fn text_is_an_idea_and_a_leading_slash_is_a_command() {
    let mut app = app();
    assert_eq!(
        submit(&mut app, "add dark mode"),
        [Action::Idea("add dark mode".into())]
    );
    assert_eq!(
        submit(&mut app, "/hotfix token leak"),
        [Action::Hotfix("token leak".into())]
    );
    assert_eq!(
        submit(&mut app, "/wake urist"),
        [Action::Wake("urist".into())]
    );
    assert!(submit(&mut app, "   ").is_empty());

    assert!(submit(&mut app, "/nope").is_empty());
    let shown = screen(&mut app, 180, 48);
    assert!(shown.contains("Unknown command"), "{shown}");
}

#[test]
fn force_merge_names_a_tracked_request() {
    let mut app = app();
    app.apply(FoundryEvent::PrUpdated(pull(
        "pr-a",
        42,
        VcsProvider::Github,
    )));
    app.apply(FoundryEvent::PrUpdated(pull(
        "pr-b",
        42,
        VcsProvider::Gitlab,
    )));

    assert!(submit(&mut app, "/force-merge 42").is_empty(), "ambiguous");
    assert!(submit(&mut app, "/force-merge 9").is_empty(), "unknown");
    assert_eq!(
        submit(&mut app, "/force-merge !42"),
        [Action::CheckMerge {
            pr_id: "pr-b".into(),
            force: true
        }]
    );
}

#[test]
fn chat_pane_strips_ansi_and_control_sequences() {
    let mut app = app();
    ask(
        &mut app,
        question(
            "q-1",
            QuestionKind::Decision,
            "\x1b]0;owned\x07safe\x1b[2J prompt ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            &["\x1b[31mred\x1b[0m"],
        ),
    );
    app.reply(Reply::Said("line\x07\r\none".into()));
    let shown = screen(&mut app, 180, 48);
    assert!(shown.contains("safe prompt"), "{shown}");
    assert!(shown.contains("[1] red"), "{shown}");
    assert!(!shown.contains("owned") && !shown.contains('\x1b') && !shown.contains('\x07'));
    assert!(!shown.contains("ghp_abcdefghijklmnop"), "{shown}");
}

#[test]
fn routine_progress_is_not_narrated_in_the_chat() {
    let mut app = app();
    let before = app.chat_lines().len();
    app.apply(FoundryEvent::ProgressUpdated {
        table: tandem::foundry::store::Table::Sprint,
        id: "s-001".into(),
        status: "open".into(),
        progress_pct: 50.0,
    });
    app.apply(FoundryEvent::PrUpdated(pull(
        "pr-a",
        1,
        VcsProvider::Github,
    )));
    assert_eq!(app.chat_lines().len(), before);
}

#[test]
fn a_status_note_to_the_chat_is_shown_without_control_characters() {
    let mut app = app();
    let note = |to_slot: u32, text: &str| {
        FoundryEvent::AgentMessageReceived(AgentMessageRecord {
            id: format!("m-{to_slot}"),
            from_slot: None,
            to_slot,
            sprint: Some("s-001".into()),
            task: None,
            kind: MessageKind::StatusNote,
            payload: json!({ "text": text, "source": "verify" }),
            status: MessageStatus::Unread,
            created_at: 1.0,
        })
    };
    app.apply(note(
        ORCHESTRATOR_SLOT,
        "Staging is healthy: s-001 goes to cleanup.\u{1b}[2J",
    ));
    app.apply(note(ORCHESTRATOR_SLOT + 1, "a note for a worker"));
    let shown = screen(&mut app, 200, 48);
    assert!(
        shown.contains("Staging is healthy: s-001 goes to cleanup."),
        "{shown}"
    );
    assert!(!shown.contains('\x1b'), "{shown}");
    assert!(!shown.contains("a note for a worker"), "{shown}");
}

#[test]
fn a_knowledgebase_answer_shows_as_a_non_blocking_line() {
    let mut app = app();
    app.apply(FoundryEvent::AgentMessageReceived(AgentMessageRecord {
        id: "m-1".into(),
        from_slot: Some(0),
        to_slot: 2,
        sprint: None,
        task: Some("t-001".into()),
        kind: MessageKind::StatusNote,
        payload: json!({ "kb_answer": { "question": "Which port?", "answer": "8080",
            "cited_paths": ["knowledgebase/ports.md"] } }),
        status: MessageStatus::Unread,
        created_at: 1.0,
    }));
    let shown = screen(&mut app, 200, 48);
    assert!(
        shown.contains("[KB Hit]") && shown.contains("8080"),
        "{shown}"
    );
    assert!(app.take_actions().is_empty());
}

#[test]
fn page_up_shows_older_lines() {
    let mut app = app();
    for n in 0..80 {
        app.reply(Reply::Said(format!("notice number {n:02}")));
    }
    let shown = screen(&mut app, 160, 30);
    assert!(shown.contains("notice number 79") && !shown.contains("notice number 40"));
    for _ in 0..3 {
        app.handle_key(&key(KeyCode::PageUp));
    }
    assert!(!screen(&mut app, 160, 30).contains("notice number 79"));
    for _ in 0..9 {
        app.handle_key(&key(KeyCode::PageDown));
    }
    assert!(screen(&mut app, 160, 30).contains("notice number 79"));
}

#[test]
fn force_merge_modal_requires_explicit_risk_ack() {
    let mut app = app();
    app.reply(Reply::ConfirmForceMerge {
        pr_id: "pr-a".into(),
        evidence: evidence(),
    });
    let shown = screen(&mut app, 160, 48);
    for part in [
        "RISK ACK",
        "PR #42",
        &HEAD[..8],
        "CI",
        "Staging",
        "Type MERGE",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }

    app.handle_key(&key(KeyCode::Enter));
    type_text(&mut app, "merge");
    app.handle_key(&key(KeyCode::Enter));
    assert!(app.take_actions().is_empty(), "lower case is not enough");

    app.handle_key(&key(KeyCode::Tab));
    type_text(&mut app, "q");
    assert!(
        !app.should_quit() && app.focus() == Focus::Input,
        "focus is trapped"
    );

    app.handle_key(&key(KeyCode::Esc));
    assert!(app.modal().is_none() && app.take_actions().is_empty());

    app.reply(Reply::ConfirmForceMerge {
        pr_id: "pr-a".into(),
        evidence: evidence(),
    });
    screen(&mut app, 160, 48);
    type_text(&mut app, "MERGE");
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(
        app.take_actions(),
        [Action::ForceMerge {
            pr_id: "pr-a".into(),
            evidence: evidence(),
            ack: ForceMergeAck {
                pr_number: 42,
                head_sha: HEAD.into(),
                bypassed_gates: vec![MergeGate::Ci, MergeGate::Staging],
                acknowledged: true,
            },
        }]
    );
    assert!(app.modal().is_none());
}

#[test]
fn a_window_too_small_to_show_the_risks_cannot_confirm_them() {
    let mut app = app();
    app.reply(Reply::ConfirmForceMerge {
        pr_id: "pr-a".into(),
        evidence: evidence(),
    });
    screen(&mut app, 40, 7);
    type_text(&mut app, "MERGE");
    app.handle_key(&key(KeyCode::Enter));
    assert!(app.take_actions().is_empty());
}

#[test]
fn a_new_head_commit_closes_the_force_merge_dialog() {
    let mut app = app();
    app.apply(FoundryEvent::PrUpdated(pull(
        "pr-a",
        42,
        VcsProvider::Github,
    )));
    app.reply(Reply::ConfirmForceMerge {
        pr_id: "pr-a".into(),
        evidence: evidence(),
    });
    let mut moved = pull("pr-a", 42, VcsProvider::Github);
    moved.head_sha = "f".repeat(40);
    app.apply(FoundryEvent::PrUpdated(moved));
    assert!(app.modal().is_none());
    assert!(screen(&mut app, 180, 48).contains("new commit"));
}

struct Desk {
    _tmp: TempDir,
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    executor: Executor<FakeFoundryDb>,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn desk(env: &'static [(&'static str, &'static str)]) -> Desk {
    let tmp = TempDir::new();
    let root = tmp.path().canonicalize().unwrap();
    tandem::foundry::store::bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let seen = calls.clone();
    let runner: CliRunner = Arc::new(move |_, args: &[String]| {
        seen.lock().unwrap().push(args.to_vec());
        let stdout = if args.get(1).map(String::as_str) == Some("view") {
            format!(r#"{{"headRefOid":"{HEAD}","state":"OPEN","isDraft":false}}"#)
        } else {
            String::new()
        };
        Ok(CliRun {
            code: 0,
            stdout,
            stderr: String::new(),
        })
    });
    let executor = Executor::new(repo.clone(), sync, root.clone())
        .with_env(Arc::new(move |name| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }))
        .with_merge_runner(Arc::new(move |_| runner.clone()));
    Desk {
        _tmp: tmp,
        root,
        repo,
        executor,
        calls,
    }
}

fn said(replies: &[Reply]) -> String {
    replies
        .iter()
        .map(|reply| match reply {
            Reply::Said(text) | Reply::Failed(text) => text.clone(),
            Reply::ConfirmForceMerge { pr_id, .. } => format!("confirm {pr_id}"),
            Reply::ConfirmApproval { label, .. } => format!("confirm {label}"),
            Reply::ConfirmCancel { sprint, .. } => format!("confirm {sprint}"),
            Reply::MergeChecked { pr_id, .. } => format!("checked {pr_id}"),
            Reply::MergeCheckFailed { error, .. } => error.clone(),
            Reply::Log { slot, .. } => format!("log {slot}"),
            Reply::Settings { .. } => "settings".to_string(),
            Reply::Antigravity(_) => "antigravity".to_string(),
            Reply::PrStatuses(_) | Reply::Activity { .. } | Reply::AutoMerge { .. } => {
                String::new()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn failed(replies: &[Reply]) -> bool {
    replies.iter().any(|r| matches!(r, Reply::Failed(_)))
}

async fn actions_of(repo: &Repo<FakeFoundryDb>) -> Vec<String> {
    repo.list::<AuditRecord>()
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.action)
        .collect()
}

fn git_repo(root: &Path) {
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "https://github.com/o/r.git"],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
}

fn tracked_pr(root: &Path) -> String {
    let hash = &sha256_hex(root.to_string_lossy().as_bytes())[..8];
    format!("pr-github-42-{hash}")
}

#[tokio::test]
async fn force_merge_chat_and_audit_logged() {
    let desk = desk(&[]);
    git_repo(&desk.root);
    let id = tracked_pr(&desk.root);
    desk.repo
        .put(pull(&id, 42, VcsProvider::Github))
        .await
        .unwrap();

    let evidence = &evidence();
    assert_eq!(evidence.unmet(), [MergeGate::Ci, MergeGate::Staging]);

    let replies = desk
        .executor
        .execute(Action::ForceMerge {
            pr_id: id.clone(),
            evidence: evidence.clone(),
            ack: ForceMergeAck {
                pr_number: 42,
                head_sha: HEAD.into(),
                bypassed_gates: evidence.unmet(),
                acknowledged: true,
            },
        })
        .await;
    assert!(!failed(&replies), "{replies:?}");
    assert!(said(&replies).contains("#42"), "{replies:?}");
    assert_eq!(desk.calls.lock().unwrap().len(), 2);
    let stored: PullRequestRecord = desk.repo.get(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, PrState::Merged);
    let audited = actions_of(&desk.repo).await;
    assert!(
        audited.iter().any(|a| a == "merge.force_executed"),
        "{audited:?}"
    );
    assert!(
        audited.iter().any(|a| a == "foundry.command"),
        "{audited:?}"
    );
}

#[tokio::test]
async fn a_terminal_marked_as_an_agent_can_do_nothing_only_the_user_may() {
    let desk = desk(&[("TANDEM_ROLE", "worker")]);
    git_repo(&desk.root);
    let id = tracked_pr(&desk.root);
    desk.repo
        .put(pull(&id, 42, VcsProvider::Github))
        .await
        .unwrap();
    desk.repo
        .put(question("q-1", QuestionKind::Decision, "?", &["a"]))
        .await
        .unwrap();

    for action in [
        Action::ForceMerge {
            pr_id: id.clone(),
            evidence: evidence(),
            ack: ForceMergeAck {
                pr_number: 42,
                head_sha: HEAD.into(),
                bypassed_gates: evidence().unmet(),
                acknowledged: true,
            },
        },
        Action::Answer {
            question: "q-1".into(),
            answer: "a".into(),
        },
        Action::Plan(None),
        Action::Build(None),
        Action::Hotfix("x".into()),
        Action::Wake("urist".into()),
        Action::Dismiss("urist".into()),
    ] {
        let replies = desk.executor.execute(action.clone()).await;
        assert!(failed(&replies), "{action:?}: {replies:?}");
        assert!(said(&replies).contains("agent"), "{replies:?}");
    }
    assert!(desk.calls.lock().unwrap().is_empty());
    let stored: QuestionRecord = desk.repo.get("q-1").await.unwrap().unwrap();
    assert_eq!(stored.status, QuestionStatus::Pending);
}

#[tokio::test]
async fn an_answer_is_stored_as_the_users_and_audited() {
    let desk = desk(&[]);
    desk.repo
        .put(question("q-1", QuestionKind::Decision, "?", &["a"]))
        .await
        .unwrap();
    let action = Action::Answer {
        question: "q-1".into(),
        answer: "a".into(),
    };
    let replies = desk.executor.execute(action.clone()).await;
    assert!(!failed(&replies), "{replies:?}");
    let stored: QuestionRecord = desk.repo.get("q-1").await.unwrap().unwrap();
    assert_eq!(stored.answer.as_deref(), Some("a"));
    assert_eq!(stored.actor.kind, ActorKind::User);
    assert!(
        actions_of(&desk.repo)
            .await
            .iter()
            .any(|a| a == "foundry.command")
    );

    assert!(
        failed(&desk.executor.execute(action).await),
        "answered once"
    );
}

#[tokio::test]
async fn plan_then_build_moves_a_written_plan_through_the_user_gate() {
    let desk = desk(&[]);
    write(
        &desk.root,
        "specs/p-001-demo/impl.md",
        "# Implementation Plan: Demo\n\n## Tasks\n- [ ] t-001: [New Feature] First\n",
    );
    write(
        &desk.root,
        "specs/p-001-demo/t-001.md",
        "# t-001: First step\n\n## Objectives\n- [ ] one\n\n## Status\n- [ ] Pending\n",
    );
    write(
        &desk.root,
        "sprints/s-001-demo/sprint.md",
        "# Sprint s-001: Demo\n\n## Metadata\n- **Status**: open\n\n| Phase | Title |\n|---|---|\n| p-001-demo | Demo |\n",
    );
    MarkdownSync::new(desk.repo.clone(), &desk.root)
        .sync_all()
        .await
        .unwrap();

    let early = desk.executor.execute(Action::Build(None)).await;
    assert!(failed(&early), "nothing has been reviewed yet: {early:?}");

    let replies = desk.executor.execute(Action::Plan(None)).await;
    assert!(!failed(&replies), "{replies:?}");
    assert!(said(&replies).contains("First step"), "{replies:?}");
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::PlanReview
    );

    let replies = desk.executor.execute(Action::Build(None)).await;
    assert!(!failed(&replies), "{replies:?}");
    let state = desk.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some("s-001-demo"));
    assert!(
        said(&replies).contains("each merge waits for your /merge"),
        "{replies:?}"
    );
}

#[tokio::test]
async fn a_dwarf_is_dismissed_and_woken_by_name_or_slot() {
    let desk = desk(&[]);
    desk.repo
        .put(AgentSlot {
            role: None,
            id: "slot-2".into(),
            slot_index: 2,
            dwarf_name: "Doren Runecarver".into(),
            dwarf_role: "Runesmith".into(),
            tech_role: "api engineer".into(),
            status: SlotStatus::IdlePub,
            current_task: None,
            pid: None,
            heartbeat_at: None,
            room: "pub".into(),
            pos_x: 0,
            pos_y: 0,
            activity: String::new(),
            mood: "upbeat".into(),
            last_task: None,
            prs_merged: 0,
            repo_id: None,
            cli: None,
            model: None,
            tools: Vec::new(),
            bubble: None,
            convo_log: Vec::new(),
            idle_since: None,
            despawned_at: None,
        })
        .await
        .unwrap();
    let status = || async {
        desk.repo
            .get::<AgentSlot>("slot-2")
            .await
            .unwrap()
            .unwrap()
            .status
    };

    let replies = desk.executor.execute(Action::Dismiss("doren".into())).await;
    assert!(!failed(&replies), "{replies:?}");
    assert_eq!(status().await, SlotStatus::TerminatedQuarters);

    let replies = desk.executor.execute(Action::Wake("@A2".into())).await;
    assert!(!failed(&replies), "{replies:?}");
    assert_eq!(status().await, SlotStatus::WakingUp);

    let replies = desk.executor.execute(Action::Wake("nobody".into())).await;
    assert!(failed(&replies), "{replies:?}");
}

#[tokio::test]
async fn an_agents_tmux_pane_is_refused_even_with_its_variables_cleared() {
    let desk = desk(&[("TMUX_PANE", "%7")]);
    let executor = desk.executor.with_pane_role(Arc::new(|pane| {
        (pane == "%7").then(|| "implementer".to_string())
    }));

    let replies = executor.execute(Action::Idea("x".into())).await;
    assert!(failed(&replies), "{}", said(&replies));
    assert!(actions_of(&desk.repo).await.is_empty());
}

#[tokio::test]
async fn waking_a_dwarf_that_was_not_dismissed_says_so() {
    let desk = desk(&[]);
    let dwarf =
        tandem::foundry::tui::personas::assign_persona(1, "backend developer", &Default::default());
    desk.repo.put(dwarf.new_slot(1)).await.unwrap();

    let replies = desk.executor.execute(Action::Wake("@A1".into())).await;

    assert!(
        said(&replies).contains("not in Quarters"),
        "{}",
        said(&replies)
    );
    assert!(actions_of(&desk.repo).await.is_empty());
}

#[tokio::test]
async fn activity_reads_running_and_just_ended_runs_and_only_host_writes() {
    let desk = desk(&[]);
    let mut slot = assign_persona(1, DEFAULT_ROLES[1], &PersonaOverrides::default()).new_slot(1);
    slot.current_task = Some("p-001-demo/t-001".into());
    desk.repo.put(slot).await.unwrap();
    let logs = tandem::foundry::store::bootstrap::factory_root(&desk.root).join("logs");
    let run = |id: &str, task: &str, status: &str, file: &str| WorkerRunRecord {
        id: id.into(),
        task: task.into(),
        sprint: None,
        runner_type: RunnerType::LocalWorktree,
        external_run_id: None,
        status: status.into(),
        tokens_used: 0,
        cost_usd: 0.0,
        log_path: Some(logs.join(file).to_string_lossy().into_owned()),
        failure_kind: None,
        route: None,
        cost_source: None,
    };
    let line = |command: &str| {
        let message = serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Bash", "input": {"command": command}}
        ]}});
        serde_json::json!({"at": 1.0, "stream": "stdout", "text": message.to_string()}).to_string()
    };
    std::fs::write(logs.join("live.ndjson"), line("cargo test")).unwrap();
    std::fs::write(logs.join("done.ndjson"), line("cargo fmt")).unwrap();
    desk.repo
        .put(run("r1", "p-001-demo/t-001", "STARTED", "live.ndjson"))
        .await
        .unwrap();
    desk.repo
        .put(run("r2", "p-001-demo/t-002", "SUCCESS", "done.ndjson"))
        .await
        .unwrap();
    let actor = Actor {
        kind: ActorKind::System,
        id: "test".into(),
    };
    for n in 0..25 {
        for action in ["forge.list_checks", "forge.push_branch"] {
            desk.repo
                .audit(
                    actor.clone(),
                    action,
                    &format!("task-{n}"),
                    serde_json::json!({}),
                )
                .await
                .unwrap();
        }
    }

    std::fs::write(logs.join("old.ndjson"), line("cargo build")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(logs.join("old.ndjson"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(600))
        .unwrap();
    desk.repo
        .put(run("r3", "p-001-demo/t-003", "SUCCESS", "old.ndjson"))
        .await
        .unwrap();

    let replies = desk.executor.execute(Action::Activity).await;

    let [Reply::Activity { agents, host }] = replies.as_slice() else {
        panic!("{replies:?}");
    };
    assert_eq!(agents.len(), 2, "{agents:?}");
    assert_eq!(agents[0].actions, ["Bash cargo test"]);
    assert!(!agents[0].ended);
    assert_eq!(agents[1].actions, ["Bash cargo fmt"]);
    assert!(agents[1].ended);
    assert_eq!(host.len(), 20);
    assert!(
        host.iter().all(|row| row.starts_with("forge.push_branch")),
        "{host:?}"
    );
}

#[test]
fn cancel_sprint_asks_and_only_the_word_confirm_goes_ahead() {
    for (typed, confirmed) in [("CONFIRM", true), ("yes", false), ("confirm", false)] {
        let mut app = app();
        assert_eq!(
            submit(&mut app, "/cancel-sprint"),
            [Action::CancelSprint { confirmed: false }]
        );
        app.reply(Reply::ConfirmCancel {
            sprint: "s-002".into(),
            lines: vec!["Stops 2 agents. 1 task returns to the queue.".into()],
        });
        let shown = screen(&mut app, 160, 48);
        assert!(shown.contains("Cancel s-002?"), "{shown}");
        assert!(shown.contains("Stops 2 agents"), "{shown}");

        let next = submit(&mut app, typed);

        let expected = confirmed.then_some(Action::CancelSprint { confirmed: true });
        assert_eq!(next, expected.into_iter().collect::<Vec<_>>(), "{typed}");
    }
}
