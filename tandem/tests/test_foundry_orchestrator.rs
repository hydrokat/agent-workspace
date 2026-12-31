use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tandem::foundry::orchestrator::contract::{BEHAVIORAL_CONTRACT, choose, yes_no};
use tandem::foundry::orchestrator::state_machine::{
    Facts, FoundryPhase, MAX_PREEMPT_DEPTH, OrchestratorError, TransitionCommand, transition,
};
use tandem::foundry::orchestrator::{Orchestrator, TransitionRequest};
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, SurrealKvDb, bootstrap};

use FactoryStatus::*;
use TransitionCommand as C;

fn ready_for_planning() -> C {
    C::ReadyForPlanning {
        spec: "p-001-demo".into(),
    }
}

fn ready_for_implementation() -> C {
    C::ReadyForImplementation {
        sprint: "s-001-demo".into(),
    }
}

fn delivered() -> C {
    C::SprintDelivered {
        prs_merged: true,
        staging_ok: true,
    }
}

fn cleaned() -> C {
    C::CleanupFinished { tree_clean: true }
}

const ALL_PHASES: [FoundryPhase; 8] = [
    Idle,
    IdeaIntake,
    Planning,
    PlanReview,
    ExecutingSprint,
    Verifying,
    Cleanup,
    HotfixPreempt,
];

fn all_commands() -> Vec<C> {
    vec![
        C::IdeaReceived,
        ready_for_planning(),
        C::PlanningFinished,
        C::PivotOrReject,
        C::RevisePlan,
        ready_for_implementation(),
        C::SprintMerged,
        C::StagingFailed,
        delivered(),
        cleaned(),
        C::TriggerHotfix,
        C::HotfixCompleted,
        C::CancelSprint,
    ]
}

fn user(
    phase: FoundryPhase,
    command: &C,
    facts: &Facts,
) -> Result<FoundryPhase, OrchestratorError> {
    transition(phase, command, ActorKind::User, facts)
}

#[test]
fn the_lifecycle_runs_from_intake_to_cleanup_and_back() {
    let facts = Facts::default();
    let steps = [
        (C::IdeaReceived, IdeaIntake),
        (ready_for_planning(), Planning),
        (C::PlanningFinished, PlanReview),
        (ready_for_implementation(), ExecutingSprint),
        (delivered(), Cleanup),
        (cleaned(), Idle),
    ];
    let mut phase = Idle;
    for (command, expected) in steps {
        phase = user(phase, &command, &facts).unwrap();
        assert_eq!(phase, expected, "after {command:?}");
    }
}

#[test]
fn a_merged_sprint_is_verified_and_a_staging_failure_sends_it_back_to_work() {
    let facts = Facts::default();
    let steps = [
        (C::SprintMerged, Verifying),
        (C::StagingFailed, ExecutingSprint),
        (C::SprintMerged, Verifying),
        (delivered(), Cleanup),
    ];
    let mut phase = ExecutingSprint;
    for (command, expected) in steps {
        phase = transition(phase, &command, ActorKind::System, &facts).unwrap();
        assert_eq!(phase, expected, "after {command:?}");
    }
    assert!(matches!(
        transition(Verifying, &C::SprintMerged, ActorKind::System, &facts),
        Err(OrchestratorError::IllegalTransition { .. })
    ));
}

#[test]
fn pivot_or_reject_returns_a_plan_in_review_to_intake() {
    let facts = Facts::default();
    assert_eq!(user(PlanReview, &C::PivotOrReject, &facts), Ok(Idle));
}

#[test]
fn every_phase_and_command_pair_matches_the_lifecycle_diagram() {
    let facts = Facts::default();
    let accepted = |phase: FoundryPhase, command: &C| -> Option<FoundryPhase> {
        match (phase, command) {
            (Idle, C::IdeaReceived) | (IdeaIntake, C::IdeaReceived) => Some(IdeaIntake),
            (Idle | IdeaIntake, C::ReadyForPlanning { .. }) => Some(Planning),
            (Planning, C::PlanningFinished) => Some(PlanReview),
            (PlanReview | Planning, C::PivotOrReject) => Some(Idle),
            (PlanReview | Planning, C::RevisePlan) => Some(Planning),
            (PlanReview, C::ReadyForImplementation { .. }) => Some(ExecutingSprint),
            (ExecutingSprint, C::SprintMerged) => Some(Verifying),
            (Verifying, C::StagingFailed) => Some(ExecutingSprint),
            (ExecutingSprint | Verifying, C::SprintDelivered { .. }) => Some(Cleanup),
            (Cleanup, C::CleanupFinished { .. }) => Some(Idle),
            (_, C::TriggerHotfix) => Some(HotfixPreempt),
            (HotfixPreempt, C::HotfixCompleted) => Some(Idle),
            (ExecutingSprint | Verifying | Cleanup, C::CancelSprint) => Some(Idle),
            _ => None,
        }
    };
    for phase in ALL_PHASES {
        for command in all_commands() {
            match (accepted(phase, &command), user(phase, &command, &facts)) {
                (Some(expected), Ok(next)) => assert_eq!(next, expected, "{phase:?} {command:?}"),
                (None, Err(OrchestratorError::IllegalTransition { .. })) => {}
                // Refused with what to do first, not as a wrong phase.
                (None, Err(OrchestratorError::PreconditionFailed(_)))
                    if phase == HotfixPreempt && command == C::CancelSprint => {}
                (expected, actual) => {
                    panic!("{phase:?} {command:?}: expected {expected:?}, got {actual:?}")
                }
            }
        }
    }
}

#[test]
fn illegal_transition_rejected() {
    let facts = Facts::default();
    for (phase, command) in [
        (Idle, cleaned()),
        (Idle, ready_for_implementation()),
        (Planning, ready_for_implementation()),
        (ExecutingSprint, ready_for_planning()),
        (Cleanup, delivered()),
        (IdeaIntake, C::HotfixCompleted),
    ] {
        assert!(
            matches!(
                user(phase, &command, &facts),
                Err(OrchestratorError::IllegalTransition { .. })
            ),
            "{phase:?} {command:?}"
        );
    }
}

#[test]
fn agent_cannot_trigger_build_or_hotfix() {
    let facts = Facts::default();
    let gates = [
        (Idle, ready_for_planning()),
        (PlanReview, ready_for_implementation()),
        (PlanReview, C::PivotOrReject),
        (PlanReview, C::RevisePlan),
        (ExecutingSprint, C::TriggerHotfix),
        (ExecutingSprint, C::CancelSprint),
    ];
    for actor in [ActorKind::Agent, ActorKind::System] {
        for (phase, command) in &gates {
            assert!(
                matches!(
                    transition(*phase, command, actor, &facts),
                    Err(OrchestratorError::UserOnlyGate { .. })
                ),
                "{actor:?} {phase:?} {command:?}"
            );
        }
    }
}

#[test]
fn only_the_system_or_the_user_may_report_delivery_cleanup_and_hotfix_completion() {
    let facts = Facts::default();
    for (phase, command) in [
        (ExecutingSprint, C::SprintMerged),
        (Verifying, C::StagingFailed),
        (Verifying, delivered()),
        (ExecutingSprint, delivered()),
        (Cleanup, cleaned()),
        (HotfixPreempt, C::HotfixCompleted),
    ] {
        assert!(matches!(
            transition(phase, &command, ActorKind::Agent, &facts),
            Err(OrchestratorError::ActorNotAllowed { .. })
        ));
        assert!(transition(phase, &command, ActorKind::System, &facts).is_ok());
    }
    assert!(transition(Planning, &C::PlanningFinished, ActorKind::Agent, &facts).is_ok());
}

#[test]
fn delivery_needs_merged_prs_and_passing_staging_and_cleanup_needs_a_clean_tree() {
    let facts = Facts::default();
    for (merged, staging) in [(false, true), (true, false), (false, false)] {
        let command = C::SprintDelivered {
            prs_merged: merged,
            staging_ok: staging,
        };
        assert!(matches!(
            user(ExecutingSprint, &command, &facts),
            Err(OrchestratorError::PreconditionFailed(_))
        ));
    }
    assert!(matches!(
        user(Cleanup, &C::CleanupFinished { tree_clean: false }, &facts),
        Err(OrchestratorError::PreconditionFailed(_))
    ));
}

#[test]
fn hotfix_is_allowed_from_every_phase_until_the_stack_is_full() {
    for phase in ALL_PHASES {
        let facts = Facts::default();
        assert_eq!(user(phase, &C::TriggerHotfix, &facts), Ok(HotfixPreempt));
    }
    let full = Facts {
        preempt_depth: MAX_PREEMPT_DEPTH,
        ..Facts::default()
    };
    assert_eq!(
        user(HotfixPreempt, &C::TriggerHotfix, &full),
        Err(OrchestratorError::PreemptStackFull(MAX_PREEMPT_DEPTH))
    );
}

#[test]
fn a_finished_hotfix_resumes_the_phase_it_interrupted() {
    let resume = Facts {
        resume_phase: Some(ExecutingSprint),
        ..Facts::default()
    };
    assert_eq!(
        user(HotfixPreempt, &C::HotfixCompleted, &resume),
        Ok(ExecutingSprint)
    );
    assert_eq!(
        user(HotfixPreempt, &C::HotfixCompleted, &Facts::default()),
        Ok(Idle)
    );
}

#[test]
fn ids_in_commands_are_validated() {
    let facts = Facts::default();
    for bad in ["", "../x", "a\nb", &"x".repeat(300)] {
        let command = C::ReadyForPlanning { spec: bad.into() };
        assert!(
            matches!(
                user(Idle, &command, &facts),
                Err(OrchestratorError::InvalidId(_))
            ),
            "{bad:?}"
        );
    }
}

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("foundry-orch-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let ws = Self { root };
        ws.write("specs/p-001-demo/impl.md", IMPL);
        ws.write("specs/p-001-demo/t-001.md", &task("t-001", "None"));
        ws.write("specs/p-001-demo/t-002.md", &task("t-002", "t-001"));
        ws.write("sprints/s-001-demo/sprint.md", SPRINT);
        ws
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root.join(rel)).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn task(code: &str, depends: &str) -> String {
    format!(
        "# {code}: Title of {code}\n\n## Objectives\n- [ ] first\n\n## Affected Paths\n- `src/{code}.rs`\n\n## Depends On\n- {depends}\n\n## Status\n- [ ] Pending\n"
    )
}

const IMPL: &str = "# Implementation Plan: Demo\n\n## Tasks\n- [ ] t-001: [New Feature] First\n- [ ] t-002: [New Feature] Second\n";
const SPRINT: &str = "# Sprint s-001: Demo\n\n## Metadata\n- **Sprint**: s-001-demo\n- **Status**: open\n\n## Prioritized Scope (MoSCoW & RICE)\n\n| Phase | Title |\n|---|---|\n| p-001-demo | Demo |\n";

fn user_actor() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

fn agent_actor() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    }
}

fn request(command: C, actor: Actor) -> TransitionRequest {
    TransitionRequest {
        command,
        actor,
        correlation_id: None,
    }
}

fn orchestrator(ws: &Workspace) -> (Orchestrator<FakeFoundryDb>, Repo<FakeFoundryDb>) {
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &ws.root));
    (Orchestrator::new(repo.clone(), sync), repo)
}

async fn audits(repo: &Repo<FakeFoundryDb>, action: &str) -> Vec<AuditRecord> {
    let mut found: Vec<AuditRecord> = repo.list().await.unwrap();
    found.retain(|a| a.action == action);
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

#[tokio::test]
async fn transitions_write_audit_records() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);

    let state = orch
        .apply(TransitionRequest {
            command: ready_for_planning(),
            actor: user_actor(),
            correlation_id: Some("req-7".into()),
        })
        .await
        .unwrap();
    assert_eq!(state.status, FactoryStatus::Planning);
    assert_eq!(state.current_spec.as_deref(), Some("p-001-demo"));

    let stored = repo.factory_state().await.unwrap();
    assert_eq!(stored, state);

    let records = audits(&repo, "orchestrator.transition").await;
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.actor, user_actor());
    assert_eq!(record.subject, "factory_state:main");
    assert_eq!(record.details["from"], "IDLE");
    assert_eq!(record.details["to"], "PLANNING");
    assert_eq!(record.details["correlation_id"], "req-7");
    assert!(record.at > 0.0);
}

#[tokio::test]
async fn refused_transitions_change_nothing_and_are_audited() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);

    let error = orch
        .apply(request(ready_for_planning(), agent_actor()))
        .await
        .unwrap_err();
    assert!(matches!(error, OrchestratorError::UserOnlyGate { .. }));
    let error = orch
        .apply(request(cleaned(), user_actor()))
        .await
        .unwrap_err();
    assert!(matches!(error, OrchestratorError::IllegalTransition { .. }));

    let state = repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::Idle);
    assert_eq!(state.current_spec, None);
    let refused = audits(&repo, "orchestrator.refused").await;
    assert_eq!(refused.len(), 2);
    assert_eq!(refused[0].actor, agent_actor());
    assert_eq!(refused[0].details["command"], "ReadyForPlanning");
    assert!(audits(&repo, "orchestrator.transition").await.is_empty());
}

#[tokio::test]
async fn entering_plan_review_syncs_the_markdown() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    for command in [ready_for_planning(), C::PlanningFinished] {
        orch.apply(request(command, user_actor())).await.unwrap();
    }

    let tasks: Vec<TaskRecord> = repo.list().await.unwrap();
    assert_eq!(tasks.len(), 2);
    let entered = audits(&repo, "orchestrator.transition").await;
    assert_eq!(entered[1].details["sync"]["added"], 2);
}

#[tokio::test]
async fn edits_made_during_plan_review_take_effect_before_the_sprint_starts() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    for command in [ready_for_planning(), C::PlanningFinished] {
        orch.apply(request(command, user_actor())).await.unwrap();
    }
    ws.write(
        "specs/p-001-demo/t-001.md",
        &ws.read("specs/p-001-demo/t-001.md")
            .replace("Title of t-001", "Renamed by hand"),
    );

    orch.apply(request(ready_for_implementation(), user_actor()))
        .await
        .unwrap();

    let first: TaskRecord = repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(first.title, "Renamed by hand");
    let state = repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some("s-001-demo"));
}

#[tokio::test]
async fn a_plan_with_a_dependency_cycle_cannot_start_a_sprint() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    for command in [ready_for_planning(), C::PlanningFinished] {
        orch.apply(request(command, user_actor())).await.unwrap();
    }
    ws.write("specs/p-001-demo/t-001.md", &task("t-001", "t-002"));

    let error = orch
        .apply(request(ready_for_implementation(), user_actor()))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OrchestratorError::PlanRejected(reason) if reason.contains("cycle")),
        "{error:?}"
    );
    let state = repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::PlanReview);
    assert_eq!(state.current_sprint, None);
}

#[tokio::test]
async fn a_broken_spec_elsewhere_does_not_block_this_sprint() {
    let ws = Workspace::new();
    ws.write("specs/p-002-other/impl.md", IMPL);
    ws.write("specs/p-002-other/t-001.md", &task("t-001", "t-002"));
    ws.write("specs/p-002-other/t-002.md", &task("t-002", "t-001"));
    let (orch, repo) = orchestrator(&ws);
    for command in [
        ready_for_planning(),
        C::PlanningFinished,
        ready_for_implementation(),
    ] {
        orch.apply(request(command, user_actor())).await.unwrap();
    }
    let state = repo.factory_state().await.unwrap();
    assert_eq!(state.status, ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some("s-001-demo"));
}

#[tokio::test]
async fn finishing_the_sprint_clears_the_current_work() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    for command in [
        ready_for_planning(),
        C::PlanningFinished,
        ready_for_implementation(),
        delivered(),
        cleaned(),
    ] {
        orch.apply(request(command, user_actor())).await.unwrap();
    }
    let state = repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::Idle);
    assert_eq!((state.current_spec, state.current_sprint), (None, None));
}

#[tokio::test]
async fn racing_commands_are_applied_one_at_a_time() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    let orch = Arc::new(orch);
    let attempts: Vec<_> = (0..8)
        .map(|_| {
            let orch = orch.clone();
            tokio::spawn(async move {
                orch.apply(request(ready_for_planning(), user_actor()))
                    .await
            })
        })
        .collect();
    let mut accepted = 0;
    for attempt in attempts {
        if attempt.await.unwrap().is_ok() {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 1);
    assert_eq!(audits(&repo, "orchestrator.transition").await.len(), 1);
}

#[tokio::test]
async fn the_inbox_serves_requests_in_order() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    let (handle, task) = orch.spawn();

    let planning = handle
        .submit(request(ready_for_planning(), user_actor()))
        .await
        .unwrap();
    assert_eq!(planning.status, FactoryStatus::Planning);
    let refused = handle
        .submit(request(C::TriggerHotfix, agent_actor()))
        .await;
    assert!(matches!(
        refused,
        Err(OrchestratorError::UserOnlyGate { .. })
    ));
    assert_eq!(
        repo.factory_state().await.unwrap().status,
        FactoryStatus::Planning
    );

    drop(handle);
    task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phase_survives_a_restart_of_the_database() {
    let ws = Workspace::new();
    let factory = bootstrap::ensure_factory_layout(&ws.root).unwrap();
    {
        let db = Arc::new(SurrealKvDb::open(&factory).await.unwrap());
        let repo = Repo::new(db.clone());
        let sync = Arc::new(MarkdownSync::new(repo.clone(), &ws.root));
        let orch = Orchestrator::new(repo, sync);
        orch.apply(request(ready_for_planning(), user_actor()))
            .await
            .unwrap();
        drop(orch);
        Arc::try_unwrap(db).ok().unwrap().close().await;
    }
    let db = Arc::new(SurrealKvDb::open(&factory).await.unwrap());
    let repo = Repo::new(db);
    let state = repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::Planning);
    assert_eq!(state.current_spec.as_deref(), Some("p-001-demo"));
}

fn slot(index: u32, role: &str, status: SlotStatus) -> AgentSlot {
    AgentSlot {
        role: None,
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: format!("Dwarf {index}"),
        dwarf_role: "Mason".into(),
        tech_role: role.into(),
        status,
        current_task: None,
        pid: None,
        heartbeat_at: None,
        room: "quarters".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "resting".into(),
        mood: "ok".into(),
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
    }
}

fn sprint_task(code: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: format!("p-001-demo/{code}"),
        spec: Some("p-001-demo".into()),
        sprint: Some("s-001-demo".into()),
        code: code.into(),
        title: code.into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status,
        objectives_done: 0,
        objectives_total: 0,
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

async fn executing(
    orch: &Orchestrator<FakeFoundryDb>,
    repo: &Repo<FakeFoundryDb>,
    tasks: &[(&str, TaskStatus)],
) {
    repo.put(slot(1, "backend", SlotStatus::Working))
        .await
        .unwrap();
    repo.put(slot(2, "Integrator", SlotStatus::TerminatedQuarters))
        .await
        .unwrap();
    repo.put(slot(3, "reviewer", SlotStatus::IdlePub))
        .await
        .unwrap();
    for command in [
        ready_for_planning(),
        C::PlanningFinished,
        ready_for_implementation(),
    ] {
        orch.apply(request(command, user_actor())).await.unwrap();
    }
    for (code, status) in tasks {
        repo.put(sprint_task(code, *status)).await.unwrap();
    }
}

#[tokio::test]
async fn finished_coding_summons_the_integrator_and_reviewer_with_a_delivery_note() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    executing(
        &orch,
        &repo,
        &[("t-001", TaskStatus::PrOpen), ("t-002", TaskStatus::Merged)],
    )
    .await;

    let sent = orch.hand_off_delivery("s-001-demo").await.unwrap();
    assert_eq!(sent.len(), 4);

    let to_integrator = repo.unread_messages(2).await.unwrap();
    let kinds: Vec<_> = to_integrator.iter().map(|m| m.kind).collect();
    assert_eq!(kinds, [MessageKind::Summon, MessageKind::Delivery]);
    assert_eq!(to_integrator[1].from_slot, None);
    assert_eq!(
        to_integrator[1].payload,
        json!({"sprint": "s-001-demo", "tasks": ["p-001-demo/t-001", "p-001-demo/t-002"]})
    );
    assert_eq!(repo.unread_messages(3).await.unwrap().len(), 2);
    assert!(repo.unread_messages(1).await.unwrap().is_empty());

    assert!(
        orch.hand_off_delivery("s-001-demo")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(repo.unread_messages(2).await.unwrap().len(), 2);
    assert_eq!(audits(&repo, "orchestrator.handoff").await.len(), 1);
}

#[tokio::test]
async fn the_handoff_waits_for_every_coding_task_and_for_the_sprint_to_be_running() {
    let ws = Workspace::new();
    let (orch, repo) = orchestrator(&ws);
    assert!(matches!(
        orch.hand_off_delivery("s-001-demo").await,
        Err(OrchestratorError::NotReady(_))
    ));

    executing(
        &orch,
        &repo,
        &[("t-001", TaskStatus::PrOpen), ("t-002", TaskStatus::Coding)],
    )
    .await;
    assert!(matches!(
        orch.hand_off_delivery("s-001-demo").await,
        Err(OrchestratorError::NotReady(_))
    ));
    assert!(matches!(
        orch.hand_off_delivery("s-009-other").await,
        Err(OrchestratorError::NotReady(_))
    ));
    assert!(repo.unread_messages(2).await.unwrap().is_empty());
}

#[test]
fn yes_no_questions_get_exactly_yes_or_no() {
    assert_eq!(yes_no(true), "Yes");
    assert_eq!(yes_no(false), "No");
}

#[test]
fn only_a_provided_choice_can_be_selected() {
    let choices = vec!["Keep".to_string(), "Remove".to_string()];
    assert_eq!(choose(&choices, "Remove"), Ok("Remove"));
    for invented in ["Keep and archive", "remove", "", "Both"] {
        assert!(
            matches!(
                choose(&choices, invented),
                Err(OrchestratorError::NotAChoice(_))
            ),
            "{invented:?}"
        );
    }
}

#[test]
fn the_behavioral_contract_states_each_rule() {
    for rule in [
        "Do not narrate",
        "`Yes` or `No` only",
        "one of the provided choices",
        "only when explicitly asked",
        "tandem foundry act",
    ] {
        assert!(BEHAVIORAL_CONTRACT.contains(rule), "{rule}");
    }
}
