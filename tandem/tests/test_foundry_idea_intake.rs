//! Idea intake: ideas queue for a feasibility run, the report becomes a card, and
//! only the user picks a direction, which reserves the phase id.
#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::orchestrator::intake::{
    Assessment, Choice, IdeaIntake, IntakeError, REJECT_OPTION, parse_report,
};
use tandem::foundry::orchestrator::planner::{Planner, PlannerConfig};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::{RunEnd, RunnerEvent};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::live::FoundryEvent;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::foundry::tui::app::{FoundryApp, Snapshot};

const REPORT: &str = r#"# Feasibility: add dark mode to the web dashboard
<!-- feasibility: {"verdict": "feasible", "effort": "M", "recommended": "Approach A: CSS variables + toggle", "unknowns": 0} -->

**Verdict**: Feasible — the theme already lives in one stylesheet
**Effort**: M — three components hard-code colours

## Context
The web dashboard.

## Approaches
| | Approach | Pros | Cons | Effort |
|---|---|---|---|---|
| A (Recommended) | CSS variables + toggle | one switch | touches every component | M |
| B | Tailwind dark: classes only | no runtime code | duplicated classes | S |

**Recommended**: A.

## Risks & regressions
- Theme tokens are duplicated in 3 files — visual tests — merge them first
- The print stylesheet — none — check it

## Next step
Run `/spec-plan` with approach A.
"#;

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "user".into(),
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "slot-0".into(),
    }
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Desk {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    agents: MockAgentRunner,
    sync: Arc<MarkdownSync<FakeFoundryDb>>,
    intake: IdeaIntake<FakeFoundryDb, MockAgentRunner>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn desk() -> Desk {
    let root =
        std::env::temp_dir().join(format!("foundry-intake-{}", uuid::Uuid::new_v4().simple()));
    for dir in [
        "specs/p-001-demo",
        "specs/phase-002",
        "specs/feasibility",
        "sprints",
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("specs/p-001-demo/impl.md"), "# Plan\n").unwrap();
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "add",
            ".",
        ],
    );
    git(
        &root,
        &[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "init",
        ],
    );
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let agents = MockAgentRunner::new().recording(repo.clone());
    let planner = Arc::new(Planner::new(
        repo.clone(),
        Arc::new(agents.clone()),
        root.clone(),
        PlannerConfig::default(),
    ));
    let orchestrator = Arc::new(Orchestrator::new(repo.clone(), sync.clone()));
    let intake = IdeaIntake::new(repo.clone(), orchestrator, planner, root.clone());
    Desk {
        root,
        repo,
        agents,
        sync,
        intake,
    }
}

fn writes_report(desk: &Desk, name: &str, text: &str) {
    let path = desk.root.join("specs/feasibility").join(name);
    let text = text.to_string();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: format!("Saved specs/feasibility/{name}"),
            files_changed: vec![],
        }],
        move || std::fs::write(path, text).unwrap(),
    );
}

async fn idea(desk: &Desk, id: &str) -> IdeaRecord {
    desk.repo.get(id).await.unwrap().unwrap()
}

async fn audits(desk: &Desk, action: &str) -> Vec<AuditRecord> {
    let all: Vec<AuditRecord> = desk.repo.list().await.unwrap();
    all.into_iter().filter(|a| a.action == action).collect()
}

#[test]
fn a_report_gives_its_verdict_effort_risks_and_options_with_the_recommended_one_first() {
    let swapped = REPORT
        .replace(
            "| A (Recommended) | CSS variables + toggle |",
            "| A | Tailwind dark: classes only |",
        )
        .replacen(
            "| B | Tailwind dark: classes only |",
            "| B (Recommended) | CSS variables + toggle |",
            1,
        );
    for text in [REPORT.to_string(), swapped] {
        let report = parse_report(&text).unwrap();
        assert_eq!(
            report.verdict,
            "Feasible — the theme already lives in one stylesheet"
        );
        assert_eq!(report.effort, "M — three components hard-code colours");
        assert_eq!(
            report.options,
            [
                "CSS variables + toggle (recommended)",
                "Tailwind dark: classes only"
            ]
        );
        assert_eq!(report.risks.len(), 2);
        assert!(report.risks[0].starts_with("Theme tokens are duplicated"));
    }
}

#[test]
fn a_report_without_its_fixed_parts_is_unreadable_rather_than_guessed() {
    let cases = [
        REPORT.replace("<!-- feasibility:", "<!-- note:"),
        REPORT.replace("\"verdict\": \"feasible\"", "\"verdict\": \"great\""),
        REPORT.replace("{\"verdict\"", "{verdict"),
        REPORT
            .lines()
            .filter(|l| !l.starts_with("| A") && !l.starts_with("| B"))
            .collect::<Vec<_>>()
            .join("\n"),
        String::new(),
    ];
    for text in cases {
        assert!(parse_report(&text).is_err(), "{text}");
    }
}

#[tokio::test]
async fn an_idea_is_numbered_queued_and_moves_the_foundry_to_intake() {
    let desk = desk();
    let first = desk
        .intake
        .submit("add dark mode to the web dashboard", &user())
        .await
        .unwrap();
    let second = desk
        .intake
        .submit("export the board as CSV", &user())
        .await
        .unwrap();

    assert_eq!(
        (first.id.as_str(), second.id.as_str()),
        ("idea-1", "idea-2")
    );
    assert_eq!(first.status, IdeaStatus::Inbox);
    assert_eq!(first.title, "add dark mode to the web dashboard");
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::IdeaIntake
    );
    assert_eq!(audits(&desk, "idea.received").await.len(), 2);
    assert!(
        desk.agents.requests().is_empty(),
        "submitting does not start an agent"
    );
}

#[tokio::test]
async fn queued_ideas_are_assessed_one_at_a_time_in_order() {
    let desk = desk();
    desk.intake
        .submit("add dark mode to the web dashboard", &user())
        .await
        .unwrap();
    desk.intake
        .submit("export the board as CSV", &user())
        .await
        .unwrap();
    writes_report(&desk, "2026-12-22-dark-mode.md", REPORT);
    writes_report(
        &desk,
        "2026-12-22-csv.md",
        &REPORT.replace("dark mode", "CSV"),
    );

    let done = desk.intake.drain().await.unwrap();

    assert_eq!(
        done,
        [
            Assessment::Ready {
                idea: "idea-1".into()
            },
            Assessment::Ready {
                idea: "idea-2".into()
            }
        ]
    );
    let prompts: Vec<String> = desk
        .agents
        .requests()
        .into_iter()
        .map(|r| r.prompt)
        .collect();
    assert!(prompts[0].contains("add dark mode") && prompts[1].contains("export the board"));
    let first = idea(&desk, "idea-1").await;
    assert_eq!(first.status, IdeaStatus::Assessed);
    assert_eq!(
        first.feasibility_path.as_deref(),
        Some("specs/feasibility/2026-12-22-dark-mode.md")
    );
    assert_eq!(
        first.verdict.as_deref(),
        Some("Feasible — the theme already lives in one stylesheet")
    );
    assert_eq!(
        first.effort.as_deref(),
        Some("M — three components hard-code colours")
    );
    assert_eq!(
        first.options,
        [
            "CSS variables + toggle (recommended)",
            "Tailwind dark: classes only",
            REJECT_OPTION
        ]
    );
}

#[tokio::test]
async fn an_unreadable_report_raises_an_alert_and_waits_for_a_retry() {
    let desk = desk();
    desk.intake.submit("add dark mode", &user()).await.unwrap();
    writes_report(
        &desk,
        "2026-12-22-dark-mode.md",
        "# Feasibility: dark mode\nIt is fine.\n",
    );

    let done = desk.intake.drain().await.unwrap();

    assert!(
        matches!(&done[..], [Assessment::Unreadable { idea, .. }] if idea == "idea-1"),
        "{done:?}"
    );
    let held = idea(&desk, "idea-1").await;
    assert_eq!(held.status, IdeaStatus::Inbox);
    assert!(held.options.is_empty(), "no choice is guessed");
    assert_eq!(audits(&desk, "idea.unreadable").await.len(), 1);

    assert!(
        desk.intake.drain().await.unwrap().is_empty(),
        "it is not assessed again on its own"
    );
    assert_eq!(desk.agents.requests().len(), 1);

    writes_report(&desk, "2026-12-22-dark-mode-2.md", REPORT);
    desk.intake.retry("I#1", &user()).await.unwrap();
    assert_eq!(
        desk.intake.drain().await.unwrap(),
        [Assessment::Ready {
            idea: "idea-1".into()
        }]
    );
}

#[tokio::test]
async fn a_report_that_is_a_link_or_outside_the_feasibility_folder_is_not_read() {
    let desk = desk();
    let outside = desk.root.join("elsewhere.md");
    std::fs::write(&outside, REPORT).unwrap();
    let link = desk.root.join("specs/feasibility/linked.md");
    desk.intake.submit("add dark mode", &user()).await.unwrap();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Saved specs/feasibility/linked.md".into(),
            files_changed: vec![],
        }],
        move || symlink(&outside, &link).unwrap(),
    );

    let done = desk.intake.drain().await.unwrap();
    assert!(
        matches!(&done[..], [Assessment::Unreadable { .. }]),
        "{done:?}"
    );

    let wrote_elsewhere = desk.root.join("specs/p-001-demo/report.md");
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Saved specs/p-001-demo/report.md".into(),
            files_changed: vec![],
        }],
        move || std::fs::write(wrote_elsewhere, REPORT).unwrap(),
    );
    desk.intake.retry("I#1", &user()).await.unwrap();
    let done = desk.intake.drain().await.unwrap();
    assert!(
        matches!(&done[..], [Assessment::Unreadable { .. }]),
        "{done:?}"
    );
}

#[tokio::test]
async fn a_failed_run_puts_the_idea_back_for_a_retry() {
    let desk = desk();
    desk.intake.submit("add dark mode", &user()).await.unwrap();
    desk.agents
        .push_ending(vec![], RunEnd::failed("budget", None));

    let done = desk.intake.drain().await.unwrap();

    assert_eq!(
        done,
        [Assessment::Failed {
            idea: "idea-1".into(),
            failure: "budget".into()
        }]
    );
    assert_eq!(idea(&desk, "idea-1").await.status, IdeaStatus::Inbox);
}

async fn assessed(desk: &Desk) {
    desk.intake
        .submit("add dark mode to the web dashboard", &user())
        .await
        .unwrap();
    writes_report(desk, "2026-12-22-dark-mode.md", REPORT);
    desk.intake.drain().await.unwrap();
}

#[tokio::test]
async fn picking_a_direction_reserves_the_next_phase_id_and_starts_planning() {
    let desk = desk();
    assessed(&desk).await;

    let choice = desk
        .intake
        .choose("I#1", "CSS variables + toggle (recommended)", &user())
        .await
        .unwrap();

    assert_eq!(
        choice,
        Choice::Planned {
            idea: "idea-1".into(),
            spec: "p-003".into()
        }
    );
    let chosen = idea(&desk, "idea-1").await;
    assert_eq!(chosen.status, IdeaStatus::Chosen);
    assert_eq!(chosen.chosen_option, Some(1));
    assert_eq!(chosen.spec.as_deref(), Some("p-003"));
    let state = desk.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::Planning);
    assert_eq!(state.current_spec.as_deref(), Some("p-003"));
    let audit = audits(&desk, "idea.chosen").await.remove(0);
    assert_eq!(audit.actor.kind, ActorKind::User);
    assert_eq!(
        audit.details["option"],
        "CSS variables + toggle (recommended)"
    );
    assert_eq!(audit.details["spec"], "p-003");
}

#[tokio::test]
async fn a_reserved_phase_id_is_not_handed_out_twice() {
    let desk = desk();
    assessed(&desk).await;
    desk.intake
        .choose("I#1", "Tailwind dark: classes only", &user())
        .await
        .unwrap();
    assert_eq!(desk.intake.next_phase().await.unwrap(), "p-004");
}

#[tokio::test]
async fn the_last_option_rejects_the_idea() {
    let desk = desk();
    assessed(&desk).await;

    let choice = desk
        .intake
        .choose("idea-1", REJECT_OPTION, &user())
        .await
        .unwrap();

    assert_eq!(
        choice,
        Choice::Rejected {
            idea: "idea-1".into()
        }
    );
    let rejected = idea(&desk, "idea-1").await;
    assert_eq!(rejected.status, IdeaStatus::Rejected);
    assert_eq!(rejected.spec, None);
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::IdeaIntake
    );
    assert_eq!(audits(&desk, "idea.rejected").await.len(), 1);
}

#[tokio::test]
async fn an_agent_cannot_pick_a_direction_and_the_refusal_is_audited() {
    let desk = desk();
    assessed(&desk).await;

    let error = desk
        .intake
        .choose("I#1", "CSS variables + toggle (recommended)", &agent())
        .await
        .unwrap_err();

    assert!(matches!(error, IntakeError::UserOnly), "{error:?}");
    assert_eq!(idea(&desk, "idea-1").await.status, IdeaStatus::Assessed);
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::IdeaIntake
    );
    let refused = audits(&desk, "orchestrator.refused").await;
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].actor.kind, ActorKind::Agent);
    assert_eq!(refused[0].details["command"], "choose");
    assert!(
        desk.intake
            .submit("an agent's idea", &agent())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_a_listed_option_can_be_picked_and_only_once() {
    let desk = desk();
    assessed(&desk).await;

    let error = desk
        .intake
        .choose("I#1", "CSS variables and a toggle", &user())
        .await
        .unwrap_err();
    assert!(matches!(error, IntakeError::NotAChoice(_)), "{error:?}");

    desk.intake
        .choose("I#1", REJECT_OPTION, &user())
        .await
        .unwrap();
    let again = desk
        .intake
        .choose("I#1", REJECT_OPTION, &user())
        .await
        .unwrap_err();
    assert!(matches!(again, IntakeError::NotWaiting(_)), "{again:?}");
}

#[tokio::test]
async fn a_pick_while_a_plan_is_under_way_is_refused_and_changes_nothing() {
    let desk = desk();
    assessed(&desk).await;
    desk.intake
        .submit("export the board as CSV", &user())
        .await
        .unwrap();
    writes_report(&desk, "2026-12-22-csv.md", REPORT);
    desk.intake.drain().await.unwrap();
    desk.intake
        .choose("I#1", "Tailwind dark: classes only", &user())
        .await
        .unwrap();

    let error = desk
        .intake
        .choose("I#2", "Tailwind dark: classes only", &user())
        .await
        .unwrap_err();

    assert!(matches!(error, IntakeError::Orchestrator(_)), "{error:?}");
    let second = idea(&desk, "idea-2").await;
    assert_eq!(second.status, IdeaStatus::Assessed);
    assert_eq!(second.spec, None);
    assert_eq!(desk.intake.next_phase().await.unwrap(), "p-004");
}

#[tokio::test]
async fn an_idea_sent_while_a_plan_is_under_way_still_queues() {
    let desk = desk();
    assessed(&desk).await;
    desk.intake
        .choose("I#1", "Tailwind dark: classes only", &user())
        .await
        .unwrap();

    let queued = desk
        .intake
        .submit("export the board as CSV", &user())
        .await
        .unwrap();

    assert_eq!(queued.status, IdeaStatus::Inbox);
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::Planning
    );
}

fn assessed_record() -> IdeaRecord {
    IdeaRecord {
        id: "idea-1".into(),
        title: "add dark mode to the web dashboard".into(),
        text: "add dark mode to the web dashboard".into(),
        status: IdeaStatus::Assessed,
        feasibility_path: Some("specs/feasibility/x.md".into()),
        verdict: Some("Feasible — one stylesheet".into()),
        effort: Some("M".into()),
        risks: vec!["Theme tokens are duplicated in 3 files".into()],
        options: vec![
            "CSS variables + toggle (recommended)".into(),
            "Tailwind dark: classes only".into(),
            REJECT_OPTION.into(),
        ],
        chosen_option: None,
        spec: None,
        actor: user(),
        created_at: 1.0,
        sprint: None,
        task_ids: Vec::new(),
        comments: Vec::new(),
    }
}

fn screen(app: &mut FoundryApp) -> String {
    let area = Rect::new(0, 0, 180, 48);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn app_with(record: IdeaRecord) -> FoundryApp {
    let mut app = FoundryApp::new(false);
    app.load(Snapshot::default());
    app.apply(FoundryEvent::IdeaUpdated(record));
    app
}

#[test]
fn the_feasibility_card_shows_in_the_chat_with_the_recommended_option_first() {
    let mut app = app_with(assessed_record());
    let shown = screen(&mut app);
    assert!(
        shown.contains("[FEASIBILITY] I#1 add dark mode to the web dashboard"),
        "{shown}"
    );
    assert!(
        shown.contains("Verdict: Feasible — one stylesheet · effort M"),
        "{shown}"
    );
    assert!(
        shown.contains("Risks: Theme tokens are duplicated in 3 files"),
        "{shown}"
    );
    assert!(
        shown.contains("[1] CSS variables + toggle (recommended)"),
        "{shown}"
    );
    assert!(shown.contains("[3] Reject the idea"), "{shown}");
}

/// A real report: long risks and options on the dashboard of a 160 by 45 terminal.
#[test]
fn a_long_feasibility_card_still_shows_its_title_verdict_and_every_option() {
    let mut record = assessed_record();
    record.verdict = Some("Feasible — fits the existing scripts, no new dependencies".into());
    record.risks = vec!["r".repeat(150), "s".repeat(150), "t".repeat(150)];
    record.options = vec![
        format!("{} (recommended)", "a standalone script ".repeat(7)),
        "a shared loader module ".repeat(7),
        "a flag and a wrapper ".repeat(7),
        REJECT_OPTION.into(),
    ];
    let mut app = app_with(record);
    let area = Rect::new(0, 0, 134, 34);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    let shown = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    for wanted in [
        "[FEASIBILITY] I#1",
        "Verdict: Feasible",
        "Risks: ",
        "more in the report",
        "[1] ",
        "[4] Reject the idea",
    ] {
        assert!(shown.contains(wanted), "{wanted} is missing:\n{shown}");
    }
}

#[test]
fn an_idea_being_assessed_shows_who_is_working_on_it() {
    let mut record = assessed_record();
    record.status = IdeaStatus::Assessing;
    let mut app = app_with(record);
    let shown = screen(&mut app);
    assert!(
        shown.contains("Assessing I#1 \"add dark mode to the web dashboard\""),
        "{shown}"
    );
    assert!(shown.contains("(planner @P1)"), "{shown}");
    assert!(
        !shown.contains("[FEASIBILITY]"),
        "no choice before the report"
    );
}

#[test]
fn an_idea_being_planned_shows_who_is_working_on_it_until_the_plan_is_ready() {
    let mut record = assessed_record();
    record.status = IdeaStatus::Chosen;
    record.spec = Some("p-001".into());
    let mut app = FoundryApp::new(false);
    let mut snapshot = Snapshot::default();
    snapshot.state.status = FactoryStatus::Planning;
    snapshot.state.current_spec = Some("p-001".into());
    app.load(snapshot.clone());
    app.apply(FoundryEvent::IdeaUpdated(record.clone()));
    let shown = screen(&mut app);
    assert!(
        shown.contains("Planning I#1 \"add dark mode to the web dashboard\""),
        "{shown}"
    );

    snapshot.state.status = FactoryStatus::PlanReview;
    let mut app = FoundryApp::new(false);
    app.load(snapshot);
    app.apply(FoundryEvent::IdeaUpdated(record));
    assert!(!screen(&mut app).contains("Planning I#1"));
}

#[test]
fn a_digit_on_an_empty_line_picks_that_option_and_free_text_is_a_note() {
    let mut app = app_with(assessed_record());
    app.handle_key(&key(KeyCode::Char('1')));
    assert_eq!(
        app.take_actions(),
        [Action::Choose {
            idea: "idea-1".into(),
            option: "CSS variables + toggle (recommended)".into()
        }]
    );
    for c in "keep the print style".chars() {
        app.handle_key(&key(KeyCode::Char(c)));
    }
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(
        app.take_actions(),
        [Action::IdeaNote {
            idea: "idea-1".into(),
            note: "keep the print style".into()
        }]
    );
}

#[test]
fn a_tampered_card_option_is_shown_without_escapes() {
    let mut record = assessed_record();
    record.options[1] = "\u{1b}[31mred\u{1b}[0m option".into();
    let mut app = app_with(record);
    let shown = screen(&mut app);
    assert!(!shown.contains('\u{1b}'));
    assert!(shown.contains("[2] red option"), "{shown}");
}

#[tokio::test]
async fn the_dashboard_queues_an_idea_and_reports_the_card_or_the_alert() {
    let desk = desk();
    let executor = Executor::with_agents(
        desk.repo.clone(),
        desk.sync.clone(),
        desk.root.clone(),
        Arc::new(desk.agents.clone()),
    )
    .with_env(Arc::new(|_| None));
    writes_report(&desk, "2026-12-22-dark-mode.md", REPORT);

    let replies = executor.execute(Action::Idea("add dark mode".into())).await;
    let said: Vec<String> = replies
        .iter()
        .map(|r| match r {
            Reply::Said(t) | Reply::Failed(t) => t.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    assert!(said.iter().any(|t| t.contains("I#1")), "{said:?}");
    assert_eq!(idea(&desk, "idea-1").await.status, IdeaStatus::Assessed);

    let replies = executor
        .execute(Action::Choose {
            idea: "idea-1".into(),
            option: REJECT_OPTION.into(),
        })
        .await;
    assert!(
        matches!(&replies[..], [Reply::Said(t)] if t.contains("rejected")),
        "{replies:?}"
    );

    let refused = executor
        .with_env(Arc::new(|name| {
            (name == "TANDEM_ROLE").then(|| "worker".to_string())
        }))
        .execute(Action::Retry("I#1".into()))
        .await;
    assert!(matches!(&refused[..], [Reply::Failed(_)]), "{refused:?}");
}

#[tokio::test]
async fn an_idea_left_assessing_by_a_crash_is_assessed_again() {
    let desk = desk();
    let mut stale = desk.intake.submit("add dark mode", &user()).await.unwrap();
    stale.status = IdeaStatus::Assessing;
    desk.repo.put(stale).await.unwrap();
    writes_report(&desk, "2026-12-22-dark-mode.md", REPORT);

    let done = desk.intake.drain().await.unwrap();

    assert_eq!(
        done,
        [Assessment::Ready {
            idea: "idea-1".into()
        }]
    );
}
