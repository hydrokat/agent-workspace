//! From a picked direction to a plan in review: lint, the `tasks.json` check,
//! the sync, the card with its diff, `/revise` and `/reject`; then `/build`:
//! the drift check and the sprint offer.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use tandem::factory::broker::checks::SprintChange;
use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::orchestrator::build_gate::{BuildError, BuildGate, BuildStep, SprintTool};
use tandem::foundry::orchestrator::intake::IdeaIntake;
use tandem::foundry::orchestrator::plan_diff::{Change, TaskView, card, diff};
use tandem::foundry::orchestrator::plan_review::{
    Lint, MAX_REVISIONS, PlanResult, PlanReview, ReviewError,
};
use tandem::foundry::orchestrator::planner::{Planner, PlannerConfig};
use tandem::foundry::orchestrator::state_machine::{Facts, TransitionCommand, transition};
use tandem::foundry::runner::RunnerEvent;
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::manifest::{ManifestTask, check_manifest, read_manifest};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::{MarkdownSync, PlannedTask};
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::foundry::tui::app::{FoundryApp, Snapshot};

const REPORT: &str = "# Feasibility: dark mode\n<!-- feasibility: {\"verdict\": \"feasible\", \"effort\": \"M\", \"recommended\": \"A\", \"unknowns\": 0} -->\n\n**Verdict**: Feasible — one stylesheet\n**Effort**: M — three components\n\n## Approaches\n| | Approach | Pros | Cons | Effort |\n|---|---|---|---|---|\n| A (Recommended) | CSS variables + toggle | a | b | M |\n\n## Risks & regressions\n- none known\n";

const SPEC: &str = "p-003-web";

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "user".into(),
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

fn task_file(code: &str, title: &str, paths: &[&str], depends: &[&str]) -> String {
    let paths: String = paths.iter().map(|p| format!("- `{p}`\n")).collect();
    let depends: String = if depends.is_empty() {
        "- None\n".into()
    } else {
        depends.iter().map(|d| format!("- {d}\n")).collect()
    };
    format!(
        "# {code}: {title}\n\n## Objectives\n- [ ] do it\n\n## Affected Paths\n{paths}\n## Depends On\n{depends}\n## Status\n- [ ] Pending\n"
    )
}

#[derive(Clone)]
struct Plan {
    tasks: Vec<(
        &'static str,
        &'static str,
        Vec<&'static str>,
        Vec<&'static str>,
    )>,
    open_questions: Vec<&'static str>,
    manifest: Option<serde_json::Value>,
}

impl Plan {
    fn new(
        tasks: Vec<(
            &'static str,
            &'static str,
            Vec<&'static str>,
            Vec<&'static str>,
        )>,
    ) -> Self {
        Self {
            tasks,
            open_questions: vec![],
            manifest: None,
        }
    }

    fn manifest(&self) -> serde_json::Value {
        self.manifest.clone().unwrap_or_else(|| {
            json!({ "tasks": self.tasks.iter().map(|(code, title, paths, deps)| json!({
                "code": code, "title": title, "owned_paths": paths, "depends_on": deps, "verify_cmd": null
            })).collect::<Vec<_>>() })
        })
    }

    fn write(&self, root: &Path) {
        let dir = root.join("specs").join(SPEC);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut plan = String::from("# Implementation Plan: Dark mode\n\n## Tasks\n");
        for (code, title, _, _) in &self.tasks {
            plan.push_str(&format!("- [ ] {code}: [New Feature] {title}\n"));
        }
        plan.push_str("\n## Open Questions\n");
        if self.open_questions.is_empty() {
            plan.push_str("- None\n");
        }
        for question in &self.open_questions {
            plan.push_str(&format!("- {question}\n"));
        }
        std::fs::write(dir.join("impl.md"), plan).unwrap();
        for (code, title, paths, deps) in &self.tasks {
            std::fs::write(
                dir.join(format!("{code}.md")),
                task_file(code, title, paths, deps),
            )
            .unwrap();
        }
        std::fs::write(dir.join("tasks.json"), self.manifest().to_string()).unwrap();
    }
}

fn first_plan() -> Plan {
    Plan::new(vec![
        (
            "t-001",
            "Theme tokens as CSS variables",
            vec!["web/src/theme"],
            vec![],
        ),
        (
            "t-002",
            "Toggle in the header",
            vec!["web/src/header"],
            vec!["t-001"],
        ),
        ("t-003", "Docs", vec!["docs"], vec!["t-002"]),
    ])
}

struct Desk {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    agents: MockAgentRunner,
    sync: Arc<MarkdownSync<FakeFoundryDb>>,
    intake: IdeaIntake<FakeFoundryDb, MockAgentRunner>,
    review: PlanReview<FakeFoundryDb, MockAgentRunner>,
    orchestrator: Arc<Orchestrator<FakeFoundryDb>>,
    lint: Arc<Mutex<Result<(), Vec<String>>>>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn lint_from(result: Arc<Mutex<Result<(), Vec<String>>>>) -> Lint {
    Arc::new(move |_, _| result.lock().unwrap().clone())
}

fn desk() -> Desk {
    let root = std::env::temp_dir().join(format!("foundry-plan-{}", uuid::Uuid::new_v4().simple()));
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
    let intake = IdeaIntake::new(
        repo.clone(),
        orchestrator.clone(),
        planner.clone(),
        root.clone(),
    );
    let lint = Arc::new(Mutex::new(Ok(())));
    let review = PlanReview::new(
        repo.clone(),
        orchestrator.clone(),
        planner,
        sync.clone(),
        root.clone(),
    )
    .with_lint(lint_from(lint.clone()));
    Desk {
        root,
        repo,
        agents,
        sync,
        intake,
        review,
        orchestrator,
        lint,
    }
}

fn agent_writes(desk: &Desk, plan: Plan) {
    let root = desk.root.clone();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Planned.".into(),
            files_changed: vec![],
        }],
        move || plan.write(&root),
    );
}

async fn picked(desk: &Desk) {
    desk.intake
        .submit("add dark mode to the web dashboard", &user())
        .await
        .unwrap();
    let root = desk.root.clone();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Saved specs/feasibility/dark.md".into(),
            files_changed: vec![],
        }],
        move || std::fs::write(root.join("specs/feasibility/dark.md"), REPORT).unwrap(),
    );
    desk.intake.drain().await.unwrap();
    desk.intake
        .choose("I#1", "CSS variables + toggle (recommended)", &user())
        .await
        .unwrap();
}

async fn in_review(desk: &Desk) -> Vec<String> {
    picked(desk).await;
    agent_writes(desk, first_plan());
    match desk.review.plan("idea-1").await.unwrap() {
        PlanResult::Ready { card, .. } => card,
        other => panic!("{other:?}"),
    }
}

async fn audits(desk: &Desk, action: &str) -> Vec<AuditRecord> {
    let all: Vec<AuditRecord> = desk.repo.list().await.unwrap();
    all.into_iter().filter(|a| a.action == action).collect()
}

fn view(code: &str, title: &str, paths: &[&str], deps: &[&str]) -> TaskView {
    TaskView {
        code: code.into(),
        title: title.into(),
        owned_paths: paths.iter().map(|p| p.to_string()).collect(),
        depends_on: deps.iter().map(|d| d.to_string()).collect(),
        verify_cmd: None,
    }
}

fn planned(code: &str, title: &str, paths: &[&str], deps: &[&str]) -> PlannedTask {
    PlannedTask {
        code: code.into(),
        title: title.into(),
        owned_paths: paths.iter().map(|p| p.to_string()).collect(),
        depends_on: deps.iter().map(|d| d.to_string()).collect(),
        verify_cmd: None,
    }
}

fn entry(code: &str, title: &str, paths: &[&str], deps: &[&str]) -> ManifestTask {
    ManifestTask {
        code: code.into(),
        title: title.into(),
        owned_paths: paths.iter().map(|p| p.to_string()).collect(),
        depends_on: deps.iter().map(|d| d.to_string()).collect(),
        verify_cmd: None,
    }
}

fn safe(path: &str) -> Option<String> {
    (!path.starts_with('/') && !path.split('/').any(|p| p == ".."))
        .then(|| path.trim_end_matches('/').to_string())
}

#[test]
fn the_diff_lists_added_removed_and_changed_tasks_in_words() {
    let old = [
        view("t-001", "Tokens", &["web/theme"], &[]),
        view("t-003", "Docs", &["docs"], &[]),
        view("t-005", "Screenshots", &[], &[]),
    ];
    let new = [
        view("t-001", "Tokens", &["web/theme"], &[]),
        view("t-002", "Toggle", &["web/header"], &["t-001"]),
        view("t-003", "Docs and screenshots", &["docs"], &[]),
    ];
    let changes = diff(&old, &new);
    assert_eq!(changes.len(), 3);
    assert!(matches!(&changes[0], Change::Added(t) if t.code == "t-002"));
    assert!(matches!(&changes[1], Change::Changed { code, field: "title", .. } if code == "t-003"));
    assert!(matches!(&changes[2], Change::Removed(t) if t.code == "t-005"));

    let lines = card("p-046-web", 3, &changes, 6);
    assert_eq!(lines[0], "[PLAN REVIEW] p-046-web · 3 tasks · DAG ok");
    assert_eq!(
        lines[1],
        "  + added t-002 Toggle  [web/header]  needs t-001"
    );
    assert_eq!(
        lines[2],
        "  ~ changed t-003 title: \"Docs\" → \"Docs and screenshots\""
    );
    assert_eq!(lines[3], "  - removed t-005 Screenshots");
    assert!(lines.last().unwrap().contains("/build") && lines.last().unwrap().contains("/revise"));

    let capped = card("p-046-web", 3, &changes, 2);
    assert!(
        capped.contains(&"  … 1 more change".to_string()),
        "{capped:?}"
    );
    assert!(card("p-046-web", 3, &[], 6)[1].contains("no task changed"));
}

#[test]
fn a_manifest_that_disagrees_with_the_task_files_lists_every_problem() {
    let files = [
        planned("t-001", "Tokens", &["web/theme"], &[]),
        planned("t-002", "Toggle", &["web/header"], &["t-001"]),
    ];
    assert!(
        check_manifest(
            &[
                entry("t-001", "Tokens", &["web/theme"], &[]),
                entry("t-002", "Toggle", &["web/header"], &["t-001"])
            ],
            &files,
            safe
        )
        .is_empty()
    );

    let problems = check_manifest(
        &[
            entry("t-001", "Tokens!", &["web/theme"], &[]),
            entry(
                "t-002",
                "Toggle",
                &["web/header", "../../etc"],
                &["t-001", "t-009"],
            ),
            entry("t-009", "Ghost", &[], &[]),
        ],
        &files,
        safe,
    );
    let all = problems.join("\n");
    assert!(all.contains("t-001: the title is"), "{all}");
    assert!(
        all.contains("\"../../etc\" is not a path inside the repository"),
        "{all}"
    );
    assert!(
        all.contains("t-009 is in tasks.json but has no task file"),
        "{all}"
    );
    assert!(all.contains("t-002: depends_on differs"), "{all}");

    let missing = check_manifest(
        &[entry("t-001", "Tokens", &["web/theme"], &[])],
        &files,
        safe,
    );
    assert!(
        missing
            .iter()
            .any(|p| p.contains("t-002 has a task file but no entry")),
        "{missing:?}"
    );

    let cycle_files = [
        planned("t-001", "A", &[], &["t-002"]),
        planned("t-002", "B", &[], &["t-001"]),
    ];
    let cycle = check_manifest(
        &[
            entry("t-001", "A", &[], &["t-002"]),
            entry("t-002", "B", &[], &["t-001"]),
        ],
        &cycle_files,
        safe,
    );
    assert!(cycle.iter().any(|p| p.contains("cycle")), "{cycle:?}");

    let twice = check_manifest(
        &[
            entry("t-001", "Tokens", &["web/theme"], &[]),
            entry("t-001", "Tokens", &["web/theme"], &[]),
            entry("x-1", "Bad", &[], &[]),
        ],
        &files[..1],
        safe,
    );
    assert!(
        twice.iter().any(|p| p.contains("listed twice")),
        "{twice:?}"
    );
    assert!(
        twice.iter().any(|p| p.contains("not a task code")),
        "{twice:?}"
    );
}

#[test]
fn a_manifest_with_unknown_fields_too_many_tasks_or_too_many_bytes_is_refused() {
    let dir = std::env::temp_dir().join(format!(
        "foundry-manifest-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |value: String| std::fs::write(dir.join("tasks.json"), value).unwrap();

    write(json!({ "tasks": [{ "code": "t-001", "title": "A", "run": "rm -rf /" }] }).to_string());
    assert!(read_manifest(&dir).unwrap_err().contains("manifest format"));
    write(json!({ "tasks": [], "extra": 1 }).to_string());
    assert!(read_manifest(&dir).is_err());
    let many: Vec<_> = (1..=201)
        .map(|n| json!({ "code": format!("t-{n:03}"), "title": "x" }))
        .collect();
    write(json!({ "tasks": many }).to_string());
    assert!(read_manifest(&dir).unwrap_err().contains("more than 200"));
    write(format!(
        "{{\"tasks\": [], \"pad\": \"{}\"}}",
        "x".repeat(300 * 1024)
    ));
    assert!(read_manifest(&dir).unwrap_err().contains("larger than"));
    std::fs::remove_file(dir.join("tasks.json")).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", dir.join("tasks.json")).unwrap();
    assert!(
        read_manifest(&dir)
            .unwrap_err()
            .contains("not a plain file")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_plan_that_passes_its_checks_goes_to_review_with_its_tasks_queued() {
    let desk = desk();
    let lines = in_review(&desk).await;

    assert_eq!(lines[0], "[PLAN REVIEW] p-003-web · 3 tasks · DAG ok");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("+ added t-002 Toggle in the header")),
        "{lines:?}"
    );
    let state = desk.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::PlanReview);
    assert_eq!(state.current_spec.as_deref(), Some(SPEC));
    let tasks: Vec<TaskRecord> = desk.repo.list().await.unwrap();
    let ours: Vec<&TaskRecord> = tasks
        .iter()
        .filter(|t| t.spec.as_deref() == Some(SPEC))
        .collect();
    assert_eq!(ours.len(), 3);
    assert!(ours.iter().all(|t| t.status == TaskStatus::Queued));
    let t2 = ours.iter().find(|t| t.code == "t-002").unwrap();
    assert_eq!(t2.depends_on, ["t-001"]);
    assert_eq!(t2.owned_paths, ["web/src/header"]);
    let prompt = desk.agents.requests().last().unwrap().prompt.clone();
    assert!(
        prompt.contains("p-003") && prompt.contains("CSS variables + toggle"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("(recommended)"),
        "the direction is the option's text"
    );
    let ready = audits(&desk, "plan.ready").await;
    assert_eq!(
        ready[0].details["plan_hash"].as_str().map(str::len),
        Some(64)
    );
}

#[tokio::test]
async fn lint_or_manifest_problems_keep_the_plan_out_of_review_and_are_listed() {
    let desk = desk();
    picked(&desk).await;
    *desk.lint.lock().unwrap() = Err(vec!["t-002: Objectives is empty".into()]);
    let mut plan = first_plan();
    plan.manifest = Some(
        json!({ "tasks": [{ "code": "t-001", "title": "Theme tokens as CSS variables", "owned_paths": ["web/src/theme"] }] }),
    );
    agent_writes(&desk, plan);

    let result = desk.review.plan("idea-1").await.unwrap();

    let PlanResult::Problems { spec, problems } = result else {
        panic!("{result:?}")
    };
    assert_eq!(spec.as_deref(), Some(SPEC));
    let all = problems.join("\n");
    assert!(all.contains("lint: t-002: Objectives is empty"), "{all}");
    assert!(
        all.contains("tasks.json: t-002 has a task file but no entry"),
        "{all}"
    );
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::Planning
    );
}

#[tokio::test]
async fn a_run_that_writes_no_phase_folder_is_a_problem_not_a_plan() {
    let desk = desk();
    picked(&desk).await;
    desk.agents.push(vec![RunnerEvent::Completed {
        summary: "Done".into(),
        files_changed: vec![],
    }]);

    let result = desk.review.plan("idea-1").await.unwrap();

    assert!(
        matches!(&result, PlanResult::Problems { spec: None, problems } if problems[0].contains("no specs/p-003-")),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_planners_open_questions_become_question_cards_once() {
    let desk = desk();
    picked(&desk).await;
    let mut plan = first_plan();
    plan.open_questions = vec!["Should the toggle remember the choice per device?"];
    agent_writes(&desk, plan.clone());
    desk.review.plan("idea-1").await.unwrap();

    let questions: Vec<QuestionRecord> = desk.repo.list().await.unwrap();
    assert_eq!(questions.len(), 1);
    assert!(
        questions[0]
            .prompt
            .contains("remember the choice per device")
    );
    assert_eq!(questions[0].status, QuestionStatus::Pending);
    assert_eq!(questions[0].actor.id, "planner");

    agent_writes(&desk, plan);
    desk.review.revise("Keep it", &user()).await.unwrap();
    let again: Vec<QuestionRecord> = desk.repo.list().await.unwrap();
    assert_eq!(again.len(), 1, "the same question is not asked twice");

    let impl_md = desk.root.join("specs").join(SPEC).join("impl.md");
    let outside = desk.root.join("elsewhere.md");
    std::fs::write(&outside, "## Open Questions\n- Read through a link?\n").unwrap();
    let mut linked = first_plan();
    linked.open_questions = vec![];
    let root = desk.root.clone();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Planned.".into(),
            files_changed: vec![],
        }],
        move || {
            linked.write(&root);
            std::fs::remove_file(&impl_md).unwrap();
            std::os::unix::fs::symlink(&outside, &impl_md).unwrap();
        },
    );
    desk.review.revise("Link it", &user()).await.unwrap();
    let linked_questions: Vec<QuestionRecord> = desk.repo.list().await.unwrap();
    assert!(
        !linked_questions
            .iter()
            .any(|q| q.prompt.contains("through a link")),
        "a linked impl.md is not read"
    );
}

#[tokio::test]
async fn a_revision_shows_what_changed_since_the_reviewed_plan() {
    let desk = desk();
    in_review(&desk).await;
    agent_writes(
        &desk,
        Plan::new(vec![
            (
                "t-001",
                "Theme tokens as CSS variables",
                vec!["web/src/theme"],
                vec![],
            ),
            (
                "t-002",
                "Toggle in the header",
                vec!["web/src/header"],
                vec!["t-001"],
            ),
        ]),
    );

    let result = desk
        .review
        .revise("Drop the docs task", &user())
        .await
        .unwrap();

    let PlanResult::Ready { card, .. } = result else {
        panic!("{result:?}")
    };
    assert_eq!(card[0], "[PLAN REVIEW] p-003-web · 2 tasks · DAG ok");
    assert!(
        card.iter()
            .any(|l| l == "  - removed t-003 Docs  [docs]  needs t-002"),
        "{card:?}"
    );
    assert!(!card.iter().any(|l| l.contains("added")), "{card:?}");
    let revised = audits(&desk, "plan.revised").await;
    assert_eq!(revised[0].details["note"], "Drop the docs task");
    assert_eq!(
        revised[0].details["plan_hash"].as_str().map(str::len),
        Some(64)
    );
    assert!(
        desk.agents
            .requests()
            .last()
            .unwrap()
            .prompt
            .contains("Drop the docs task")
    );
}

#[tokio::test]
async fn the_sixth_revision_is_refused_with_a_question() {
    let desk = desk();
    in_review(&desk).await;
    for round in 0..MAX_REVISIONS {
        agent_writes(&desk, first_plan());
        let result = desk
            .review
            .revise(&format!("round {round}"), &user())
            .await
            .unwrap();
        assert!(matches!(result, PlanResult::Ready { .. }), "{result:?}");
    }

    let error = desk.review.revise("once more", &user()).await.unwrap_err();

    assert!(matches!(error, ReviewError::ReviseLimit), "{error:?}");
    assert_eq!(
        desk.agents.requests().len(),
        2 + MAX_REVISIONS,
        "no sixth run"
    );
    let questions: Vec<QuestionRecord> = desk.repo.list().await.unwrap();
    assert!(
        questions
            .iter()
            .any(|q| q.prompt.contains("revised 5 times")),
        "{questions:?}"
    );
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::PlanReview
    );
}

#[tokio::test]
async fn an_agent_cannot_revise_or_reject_a_plan() {
    let desk = desk();
    in_review(&desk).await;
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "planner".into(),
    };

    assert!(matches!(
        desk.review.revise("widen my rules", &agent).await,
        Err(ReviewError::UserOnly)
    ));
    assert!(matches!(
        desk.review.reject(&agent).await,
        Err(ReviewError::UserOnly)
    ));

    let refused = audits(&desk, "orchestrator.refused").await;
    let commands: Vec<&str> = refused
        .iter()
        .filter_map(|a| a.details["command"].as_str())
        .collect();
    assert_eq!(commands, ["revise", "reject"]);
    assert_eq!(
        desk.repo.factory_state().await.unwrap().status,
        FactoryStatus::PlanReview
    );
    let facts = Facts::default();
    for actor in [ActorKind::Agent, ActorKind::System] {
        assert!(
            transition(
                FactoryStatus::PlanReview,
                &TransitionCommand::RevisePlan,
                actor,
                &facts
            )
            .is_err()
        );
        assert!(
            transition(
                FactoryStatus::PlanReview,
                &TransitionCommand::PivotOrReject,
                actor,
                &facts
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn rejecting_a_plan_returns_to_idle_and_rejects_its_idea() {
    let desk = desk();
    in_review(&desk).await;

    assert_eq!(desk.review.reject(&user()).await.unwrap(), SPEC);

    let state = desk.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::Idle);
    assert_eq!(state.current_spec, None);
    let idea: IdeaRecord = desk.repo.get("idea-1").await.unwrap().unwrap();
    assert_eq!(idea.status, IdeaStatus::Rejected);
    assert_eq!(
        audits(&desk, "plan.rejected").await[0].details["plan_hash"]
            .as_str()
            .map(str::len),
        Some(64)
    );
}

#[tokio::test]
async fn a_plan_whose_checks_failed_can_be_revised_or_rejected() {
    let desk = desk();
    picked(&desk).await;
    *desk.lint.lock().unwrap() = Err(vec!["broken".into()]);
    agent_writes(&desk, first_plan());
    desk.review.plan("idea-1").await.unwrap();

    *desk.lint.lock().unwrap() = Ok(());
    agent_writes(&desk, first_plan());
    let result = desk.review.revise("Fix the lint", &user()).await.unwrap();
    assert!(matches!(result, PlanResult::Ready { .. }), "{result:?}");
    let prompt = desk.agents.requests().last().unwrap().prompt.clone();
    assert!(
        prompt.contains("specs/p-003-web/"),
        "the revision names the folder the planner wrote: {prompt}"
    );
}

#[test]
fn revise_and_reject_follow_the_state_machine() {
    let facts = Facts::default();
    let user = ActorKind::User;
    assert_eq!(
        transition(
            FactoryStatus::PlanReview,
            &TransitionCommand::RevisePlan,
            user,
            &facts
        ),
        Ok(FactoryStatus::Planning)
    );
    assert_eq!(
        transition(
            FactoryStatus::Planning,
            &TransitionCommand::RevisePlan,
            user,
            &facts
        ),
        Ok(FactoryStatus::Planning)
    );
    assert_eq!(
        transition(
            FactoryStatus::Planning,
            &TransitionCommand::PivotOrReject,
            user,
            &facts
        ),
        Ok(FactoryStatus::Idle)
    );
    assert!(
        transition(
            FactoryStatus::ExecutingSprint,
            &TransitionCommand::RevisePlan,
            user,
            &facts
        )
        .is_err()
    );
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

#[tokio::test]
async fn the_dashboard_shows_a_revised_plans_diff_in_the_chat() {
    let desk = desk();
    let executor = Executor::with_agents(
        desk.repo.clone(),
        desk.sync.clone(),
        desk.root.clone(),
        Arc::new(desk.agents.clone()),
    )
    .with_lint(lint_from(desk.lint.clone()))
    .with_env(Arc::new(|_| None));
    executor
        .execute(Action::Idea("add dark mode to the web dashboard".into()))
        .await;
    let root = desk.root.clone();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Saved specs/feasibility/dark.md".into(),
            files_changed: vec![],
        }],
        move || std::fs::write(root.join("specs/feasibility/dark.md"), REPORT).unwrap(),
    );
    executor.execute(Action::Retry("I#1".into())).await;
    agent_writes(&desk, first_plan());
    let picked = executor
        .execute(Action::Choose {
            idea: "idea-1".into(),
            option: "CSS variables + toggle (recommended)".into(),
        })
        .await;
    assert!(
        picked
            .iter()
            .any(|r| matches!(r, Reply::Said(t) if t.contains("[PLAN REVIEW] p-003-web"))),
        "{picked:?}"
    );

    let mut revised = first_plan();
    revised.tasks[2].1 = "Docs and screenshots";
    agent_writes(&desk, revised);
    let replies = executor
        .execute(Action::Revise("Fold the screenshots into the docs".into()))
        .await;

    let mut app = FoundryApp::new(false);
    app.load(Snapshot::default());
    replies.into_iter().for_each(|reply| app.reply(reply));
    let shown = screen(&mut app);
    assert!(
        shown.contains("[PLAN REVIEW] p-003-web · 3 tasks · DAG ok"),
        "{shown}"
    );
    assert!(
        shown.contains("~ changed t-003 title: \"Docs\" → \"Docs and"),
        "{shown}"
    );

    let rejected = executor.execute(Action::Reject).await;
    assert!(
        matches!(&rejected[..], [Reply::Said(t)] if t.contains("rejected")),
        "{rejected:?}"
    );
}

const OPEN_SPRINT: &str = "s-030-current";

fn sprint_md(id: &str, status: &str, committed: f64, phases: &[&str]) -> String {
    let rows: String = phases
        .iter()
        .map(|p| format!("| {p} | Must Have |\n"))
        .collect();
    format!(
        "# Sprint {id}\n\n## Metadata\n- **Sprint**: {id}\n- **Status**: {status}\n- **AI-Assisted Capacity Limit**: 5.0 Days\n- **Committed Capacity**: {committed:.1} Days\n\n## Prioritized Scope (MoSCoW & RICE)\n\n| Phase | MoSCoW |\n|---|---|\n{rows}"
    )
}

fn write_sprint(root: &Path, id: &str, text: &str) {
    std::fs::create_dir_all(root.join("sprints").join(id)).unwrap();
    std::fs::write(root.join("sprints").join(id).join("sprint.md"), text).unwrap();
}

/// A stand-in for `sprints.py` that records each change and writes what `write` says.
fn tool_writing(
    calls: Arc<Mutex<Vec<SprintChange>>>,
    write: impl Fn(&Path, &SprintChange) -> Result<serde_json::Value, String> + Send + Sync + 'static,
) -> SprintTool {
    Arc::new(move |root, change| {
        calls.lock().unwrap().push(change.clone());
        write(root, change)
    })
}

fn gate(desk: &Desk, tool: SprintTool) -> BuildGate<FakeFoundryDb> {
    BuildGate::new(
        desk.repo.clone(),
        desk.orchestrator.clone(),
        desk.sync.clone(),
        desk.root.clone(),
    )
    .with_sprint_tool(tool)
}

fn no_tool() -> SprintTool {
    Arc::new(|_, change| panic!("no sprint change expected: {change:?}"))
}

async fn state(desk: &Desk) -> FactoryState {
    desk.repo.factory_state().await.unwrap()
}

#[tokio::test]
async fn a_plan_edited_after_review_is_refused_with_the_changed_files() {
    let desk = desk();
    in_review(&desk).await;
    let dir = desk.root.join("specs").join(SPEC);
    std::fs::write(
        dir.join("t-002.md"),
        task_file(
            "t-002",
            "Toggle in the footer",
            &["web/src/footer"],
            &["t-001"],
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("t-004.md"),
        task_file("t-004", "Extra", &["web"], &[]),
    )
    .unwrap();
    std::fs::remove_file(dir.join("tasks.json")).unwrap();
    std::fs::write(dir.join("notes.md"), "not a plan file").unwrap();

    let error = gate(&desk, no_tool())
        .build(None, &user())
        .await
        .unwrap_err();

    let BuildError::Drift { files, .. } = &error else {
        panic!("{error:?}")
    };
    assert_eq!(files, &["t-002.md", "t-004.md", "tasks.json"]);
    assert!(
        error
            .to_string()
            .contains("p-003-web changed after review: t-002.md, t-004.md, tasks.json"),
        "{error}"
    );
    assert_eq!(state(&desk).await.status, FactoryStatus::PlanReview);
}

#[tokio::test]
async fn a_plan_in_an_open_sprint_builds_without_a_question() {
    let desk = desk();
    in_review(&desk).await;
    write_sprint(
        &desk.root,
        OPEN_SPRINT,
        &sprint_md(OPEN_SPRINT, "open", 2.0, &[SPEC]),
    );
    desk.sync.sync_all().await.unwrap();

    let step = gate(&desk, no_tool()).build(None, &user()).await.unwrap();

    assert_eq!(
        step,
        BuildStep::Built {
            sprint: OPEN_SPRINT.into(),
            changed: false
        }
    );
    let state = state(&desk).await;
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some(OPEN_SPRINT));
}

#[tokio::test]
async fn a_plan_in_no_sprint_is_offered_to_the_open_sprint_with_its_load() {
    let desk = desk();
    in_review(&desk).await;
    write_sprint(
        &desk.root,
        OPEN_SPRINT,
        &sprint_md(OPEN_SPRINT, "open", 4.0, &["p-001-demo"]),
    );
    desk.sync.sync_all().await.unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let gate = gate(
        &desk,
        tool_writing(calls.clone(), |root, _| {
            write_sprint(
                root,
                OPEN_SPRINT,
                &sprint_md(OPEN_SPRINT, "open", 5.5, &["p-001-demo", SPEC]),
            );
            Ok(json!({ "sprint": OPEN_SPRINT, "added": SPEC }))
        }),
    );

    let BuildStep::Offered { question, prompt } = gate.build(None, &user()).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        prompt,
        "p-003-web is in no open sprint. Add it to s-030-current (1.5 days of work)? It takes s-030-current from 4.0 to 5.5 of 5.0 days. That is over capacity."
    );
    let card: QuestionRecord = desk.repo.get(&question).await.unwrap().unwrap();
    assert_eq!(card.options, ["Yes, add p-003-web to s-030-current", "No"]);
    assert!(
        calls.lock().unwrap().is_empty(),
        "nothing is changed before the answer"
    );
    assert_eq!(state(&desk).await.status, FactoryStatus::PlanReview);

    let step = gate
        .settle(&question, "Yes, add p-003-web to s-030-current", &user())
        .await
        .unwrap();

    assert_eq!(
        step,
        Some(BuildStep::Built {
            sprint: OPEN_SPRINT.into(),
            changed: true
        })
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [SprintChange::AddPhase {
            sprint: OPEN_SPRINT.into(),
            phase: SPEC.into(),
            effort: 1.5
        }]
    );
    assert_eq!(state(&desk).await.status, FactoryStatus::ExecutingSprint);
    assert_eq!(audits(&desk, "build.sprint_changed").await.len(), 1);
}

#[tokio::test]
async fn a_locked_sprint_in_the_way_is_refused_with_the_reason() {
    let desk = desk();
    in_review(&desk).await;
    write_sprint(
        &desk.root,
        "s-030-frozen",
        &sprint_md("s-030-frozen", "locked", 3.0, &["p-001-demo"]),
    );
    desk.sync.sync_all().await.unwrap();

    let error = gate(&desk, no_tool())
        .build(None, &user())
        .await
        .unwrap_err();

    assert!(
        matches!(&error, BuildError::Locked { sprint, .. } if sprint == "s-030-frozen"),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("s-030-frozen is locked"),
        "{error}"
    );
    let questions: Vec<QuestionRecord> = desk.repo.list().await.unwrap();
    assert!(questions.is_empty());
}

#[tokio::test]
async fn no_changes_nothing_and_only_a_listed_choice_from_you_counts() {
    let desk = desk();
    in_review(&desk).await;
    let gate = gate(&desk, no_tool());
    let BuildStep::Offered { question, .. } = gate.build(None, &user()).await.unwrap() else {
        panic!()
    };
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "planner".into(),
    };

    assert!(matches!(
        gate.settle(&question, "No", &agent).await,
        Err(BuildError::UserOnly)
    ));
    assert!(
        gate.settle(&question, "yes please", &user()).await.is_err(),
        "not one of the choices"
    );
    let pending: QuestionRecord = desk.repo.get(&question).await.unwrap().unwrap();
    assert_eq!(pending.status, QuestionStatus::Pending);

    let step = gate.settle(&question, "No", &user()).await.unwrap();

    assert_eq!(step, Some(BuildStep::Declined { spec: SPEC.into() }));
    assert_eq!(state(&desk).await.status, FactoryStatus::PlanReview);
    assert!(
        !desk.root.join("sprints").read_dir().unwrap().any(|_| true),
        "no sprint was written"
    );
    assert_eq!(
        gate.settle("q-other", "No", &user()).await.unwrap(),
        None,
        "other questions are not the gate's"
    );
}

#[tokio::test]
async fn an_answer_an_agent_suggested_still_waits_for_yours() {
    let desk = desk();
    in_review(&desk).await;
    let gate = gate(&desk, no_tool());
    let BuildStep::Offered { question, .. } = gate.build(None, &user()).await.unwrap() else {
        panic!()
    };
    desk.repo
        .update::<QuestionRecord>(&question, |q| {
            q.status = QuestionStatus::Processing;
            q.answer = Some(format!("Yes, create a sprint for {SPEC}"));
        })
        .await
        .unwrap();
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "guildmaster".into(),
    };
    assert!(matches!(
        gate.settle(&question, "No", &agent).await,
        Err(BuildError::UserOnly)
    ));

    let step = gate.settle(&question, "No", &user()).await.unwrap();

    assert_eq!(step, Some(BuildStep::Declined { spec: SPEC.into() }));
    assert!(
        gate.settle(&question, "No", &user()).await.is_err(),
        "a question is answered once"
    );
}

#[tokio::test]
async fn a_failed_import_undoes_the_new_sprint_and_leaves_the_plan_in_review() {
    let desk = desk();
    in_review(&desk).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let gate = gate(
        &desk,
        tool_writing(calls.clone(), |root, _| {
            write_sprint(
                root,
                "s-001-p-003-web",
                &sprint_md("s-001-p-003-web", "open", 1.5, &["p-001-demo"]),
            );
            Ok(json!({ "sprint": "s-001-p-003-web" }))
        }),
    );
    let BuildStep::Offered { question, .. } = gate.build(None, &user()).await.unwrap() else {
        panic!()
    };

    let error = gate
        .settle(&question, "Yes, create a sprint for p-003-web", &user())
        .await
        .unwrap_err();

    assert!(
        error.to_string().contains("does not hold p-003-web"),
        "{error}"
    );
    assert!(matches!(
        calls.lock().unwrap()[0],
        SprintChange::Create { .. }
    ));
    assert!(
        !desk.root.join("sprints/s-001-p-003-web").exists(),
        "the new sprint is removed"
    );
    assert!(
        desk.repo
            .get::<SprintRecord>("s-001-p-003-web")
            .await
            .unwrap()
            .is_none()
    );
    let tasks: Vec<TaskRecord> = desk.repo.list().await.unwrap();
    assert!(tasks.iter().all(|t| t.sprint.is_none()), "{tasks:?}");
    assert_eq!(state(&desk).await.status, FactoryStatus::PlanReview);
    assert_eq!(audits(&desk, "build.sprint_undone").await.len(), 1);
}

#[tokio::test]
async fn a_failed_build_puts_the_open_sprint_file_back() {
    let desk = desk();
    in_review(&desk).await;
    let original = sprint_md(OPEN_SPRINT, "open", 1.0, &["p-001-demo"]);
    write_sprint(&desk.root, OPEN_SPRINT, &original);
    desk.sync.sync_all().await.unwrap();
    let gate = gate(
        &desk,
        tool_writing(Arc::new(Mutex::new(Vec::new())), |root, _| {
            write_sprint(root, OPEN_SPRINT, "# broken\n");
            Err("sprints.py: phase p-003-web already in sprint".into())
        }),
    );
    let BuildStep::Offered { question, .. } = gate.build(None, &user()).await.unwrap() else {
        panic!()
    };

    let error = gate
        .settle(
            &question,
            &format!("Yes, add {SPEC} to {OPEN_SPRINT}"),
            &user(),
        )
        .await
        .unwrap_err();

    assert!(error.to_string().contains("already in sprint"), "{error}");
    let restored = std::fs::read_to_string(
        desk.root
            .join("sprints")
            .join(OPEN_SPRINT)
            .join("sprint.md"),
    )
    .unwrap();
    assert_eq!(restored, original);
    assert_eq!(state(&desk).await.status, FactoryStatus::PlanReview);
}

#[tokio::test]
async fn an_agent_cannot_build_and_the_argv_refuses_bad_ids() {
    let desk = desk();
    in_review(&desk).await;
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "coder".into(),
    };
    assert!(matches!(
        gate(&desk, no_tool()).build(None, &agent).await,
        Err(BuildError::UserOnly)
    ));
    assert_eq!(state(&desk).await.status, FactoryStatus::PlanReview);

    use tandem::factory::broker::checks::sprint_via_sprints_py;
    for change in [
        SprintChange::Create {
            phase: "p-003-web; rm -rf /".into(),
            effort: 1.0,
        },
        SprintChange::Create {
            phase: "--status=locked".into(),
            effort: 1.0,
        },
        SprintChange::Create {
            phase: "p-003-web".into(),
            effort: f64::NAN,
        },
        SprintChange::AddPhase {
            sprint: "../s-001-x".into(),
            phase: "p-003-web".into(),
            effort: 1.0,
        },
    ] {
        let error = sprint_via_sprints_py(&desk.root, &change).unwrap_err();
        assert!(
            !error.contains("not in this workspace"),
            "refused before running anything: {error}"
        );
    }
}

fn install_sprints_py(root: &Path) -> bool {
    if Command::new("python3").arg("--version").output().is_err() {
        return false;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../templates/skills/pm-new-sprint");
    let target = root.join(".agents/skills/pm-new-sprint");
    for sub in ["scripts", "assets"] {
        std::fs::create_dir_all(target.join(sub)).unwrap();
        for entry in std::fs::read_dir(source.join(sub)).unwrap().flatten() {
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), target.join(sub).join(entry.file_name())).unwrap();
            }
        }
    }
    true
}

/// The handover's M2 Definition of Done: from an idea string to a reviewed plan
/// with its task DAG in the store, a hand edit caught by `/build`, and a clean
/// move to `EXECUTING_SPRINT` in a sprint written by the real `sprints.py`.
#[tokio::test]
async fn from_an_idea_to_executing_sprint_on_the_dashboard() {
    let desk = desk();
    if !install_sprints_py(&desk.root) {
        eprintln!("python3 is not available: skipped");
        return;
    }
    let executor = Executor::with_agents(
        desk.repo.clone(),
        desk.sync.clone(),
        desk.root.clone(),
        Arc::new(desk.agents.clone()),
    )
    .with_lint(lint_from(desk.lint.clone()))
    .with_env(Arc::new(|_| None));
    let root = desk.root.clone();
    desk.agents.push_effect(
        vec![RunnerEvent::Completed {
            summary: "Saved specs/feasibility/dark.md".into(),
            files_changed: vec![],
        }],
        move || std::fs::write(root.join("specs/feasibility/dark.md"), REPORT).unwrap(),
    );
    executor
        .execute(Action::Idea("add dark mode to the web dashboard".into()))
        .await;
    agent_writes(&desk, first_plan());
    let picked = executor
        .execute(Action::Choose {
            idea: "idea-1".into(),
            option: "CSS variables + toggle (recommended)".into(),
        })
        .await;
    assert!(
        picked
            .iter()
            .any(|r| matches!(r, Reply::Said(t) if t.contains("[PLAN REVIEW] p-003-web"))),
        "{picked:?}"
    );
    let tasks: Vec<TaskRecord> = desk.repo.list().await.unwrap();
    let dag: Vec<(String, Vec<String>)> = tasks
        .iter()
        .filter(|t| t.spec.as_deref() == Some(SPEC))
        .map(|t| (t.code.clone(), t.depends_on.clone()))
        .collect();
    assert_eq!(dag.len(), 3);
    assert!(
        dag.contains(&("t-003".into(), vec!["t-002".into()])),
        "{dag:?}"
    );

    let t3 = desk.root.join("specs").join(SPEC).join("t-003.md");
    std::fs::write(
        &t3,
        task_file("t-003", "Docs, edited by hand", &["docs"], &["t-002"]),
    )
    .unwrap();
    let refused = executor.execute(Action::Build(None)).await;
    assert!(
        matches!(&refused[..], [Reply::Failed(t)] if t.contains("changed after review: t-003.md")),
        "{refused:?}"
    );

    let again = executor.execute(Action::Plan(None)).await;
    assert!(
        matches!(&again[..], [Reply::Said(t)] if t.contains("Docs, edited by hand")),
        "{again:?}"
    );
    let offered = executor.execute(Action::Build(None)).await;
    assert!(
        matches!(&offered[..], [Reply::Said(t)] if t.contains("Create a sprint for it")),
        "{offered:?}"
    );

    let built = executor
        .execute(Action::Answer {
            question: format!("question-build-{SPEC}"),
            answer: format!("Yes, create a sprint for {SPEC}"),
        })
        .await;

    assert!(
        matches!(&built[..], [Reply::Said(t)] if t.contains("approved for building")
            && t.contains("opens a pull request for each task")
            && t.contains("each merge waits for your /merge")),
        "{built:?}"
    );
    let state = state(&desk).await;
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    let sprint = state.current_sprint.clone().unwrap();
    assert!(sprint.starts_with("s-001-"), "{sprint}");
    let written =
        std::fs::read_to_string(desk.root.join("sprints").join(&sprint).join("sprint.md")).unwrap();
    assert!(written.contains(SPEC), "{written}");
    let tasks: Vec<TaskRecord> = desk.repo.list().await.unwrap();
    assert!(
        tasks
            .iter()
            .filter(|t| t.spec.as_deref() == Some(SPEC))
            .all(|t| t.sprint.as_deref() == Some(sprint.as_str()))
    );
}
