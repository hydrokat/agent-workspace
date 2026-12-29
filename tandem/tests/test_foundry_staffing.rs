//! Idle agents, the ten-minute despawn, and who gets a task when agents are short.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tandem::factory::redact::RedactContext;
use tandem::foundry::orchestrator::idle::{
    DESPAWN_AFTER_SECS, VISIT_SECS, restart_idle_clock, sweep,
};
use tandem::foundry::orchestrator::staffing::{WAITING_NOTE, staff};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::mcp::foundry_agents;

const TASK: &str = "p-001-demo/t-001";

struct Fixture {
    repo: Repo<FakeFoundryDb>,
    now: Arc<AtomicU64>,
}

impl Fixture {
    async fn new(max_workers: u32, slots: Vec<AgentSlot>) -> Self {
        let now = Arc::new(AtomicU64::new(1_000));
        let clock = now.clone();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()))
            .with_clock(Arc::new(move || clock.load(Ordering::SeqCst) as f64));
        let mut state = repo.factory_state().await.unwrap();
        state.max_workers = max_workers;
        repo.put(state).await.unwrap();
        for slot in slots {
            repo.put(slot).await.unwrap();
        }
        Self { repo, now }
    }

    fn pass(&self, secs: f64) {
        self.now.fetch_add(secs as u64, Ordering::SeqCst);
    }

    async fn slot(&self, index: u32) -> AgentSlot {
        self.repo
            .get(&format!("slot-{index}"))
            .await
            .unwrap()
            .unwrap()
    }

    async fn pause(&self, paused: bool) {
        self.repo
            .update::<FactoryState>(FACTORY_STATE_ID, |state| state.paused = paused)
            .await
            .unwrap();
    }

    async fn audited(&self, action: &str) -> usize {
        let rows: Vec<AuditRecord> = self.repo.list().await.unwrap();
        rows.iter().filter(|row| row.action == action).count()
    }

    async fn call_as(&self, actor: Actor, tool: &str, args: Value) -> Value {
        let reply =
            foundry_agents::call_tool(tool, args, &self.repo, actor, &RedactContext::default())
                .await
                .unwrap();
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    async fn call(&self, tool: &str, args: Value) -> Value {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "orchestrator".into(),
        };
        self.call_as(actor, tool, args).await
    }
}

fn slot(index: u32, tech_role: &str, status: SlotStatus, task: Option<&str>) -> AgentSlot {
    AgentSlot {
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: format!("Dwarf {index}"),
        dwarf_role: "Mason".into(),
        tech_role: tech_role.into(),
        role: SlotRole::for_tech_role(tech_role),
        status,
        current_task: task.map(Into::into),
        pid: None,
        heartbeat_at: None,
        room: "FORGE".into(),
        pos_x: 0,
        pos_y: 0,
        activity: String::new(),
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

fn idle(index: u32, role: &str) -> AgentSlot {
    slot(index, role, SlotStatus::IdlePub, None)
}

fn busy(index: u32, role: &str) -> AgentSlot {
    let mut slot = slot(index, role, SlotStatus::Working, Some("planning: plan"));
    slot.heartbeat_at = Some(1_000.0);
    slot
}

fn task(status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: TASK.into(),
        spec: None,
        sprint: None,
        code: "t-001".into(),
        title: "Task".into(),
        file_path: None,
        content_hash: None,
        owned_paths: Vec::new(),
        depends_on: Vec::new(),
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

#[tokio::test]
async fn an_agent_is_despawned_only_after_more_than_ten_idle_minutes() {
    let fx = Fixture::new(5, vec![idle(1, "coder")]).await;
    assert!(sweep(&fx.repo).await.unwrap().is_empty());
    assert_eq!(fx.slot(1).await.idle_since, Some(1_000.0));

    fx.pass(DESPAWN_AFTER_SECS);
    assert!(
        sweep(&fx.repo).await.unwrap().is_empty(),
        "exactly ten minutes"
    );
    assert_eq!(fx.slot(1).await.status, SlotStatus::IdlePub);

    fx.pass(1.0);
    assert_eq!(sweep(&fx.repo).await.unwrap(), ["slot-1"]);
    let gone = fx.slot(1).await;
    assert_eq!(gone.status, SlotStatus::TerminatedQuarters);
    assert_eq!(gone.despawned_at, Some(1_601.0));
    assert_eq!(fx.audited("foundry.agent.despawn").await, 1);
    assert!(sweep(&fx.repo).await.unwrap().is_empty(), "only once");
}

#[tokio::test]
async fn the_guildmaster_and_busy_agents_are_never_despawned() {
    let mut paused = slot(3, "coder", SlotStatus::PausedHotfix, None);
    paused.idle_since = Some(1.0);
    let fx = Fixture::new(5, vec![idle(0, "orchestrator"), busy(1, "planner"), paused]).await;
    for _ in 0..3 {
        assert!(sweep(&fx.repo).await.unwrap().is_empty());
        fx.pass(DESPAWN_AFTER_SECS * 2.0);
    }
    assert_eq!(fx.slot(0).await.status, SlotStatus::IdlePub);
    assert_eq!(fx.slot(1).await.status, SlotStatus::Working);
    assert_eq!(fx.slot(3).await.status, SlotStatus::PausedHotfix);
}

#[tokio::test]
async fn pausing_and_reopening_the_foundry_restart_the_ten_minutes() {
    let fx = Fixture::new(5, vec![idle(1, "coder")]).await;
    sweep(&fx.repo).await.unwrap();
    fx.pass(500.0);
    fx.pause(true).await;
    sweep(&fx.repo).await.unwrap();
    assert_eq!(fx.slot(1).await.idle_since, None);
    fx.pass(5_000.0);
    assert!(sweep(&fx.repo).await.unwrap().is_empty());

    fx.pause(false).await;
    sweep(&fx.repo).await.unwrap();
    fx.pass(500.0);
    restart_idle_clock(&fx.repo).await.unwrap();
    sweep(&fx.repo).await.unwrap();
    fx.pass(500.0);
    assert!(sweep(&fx.repo).await.unwrap().is_empty());
    assert_eq!(fx.slot(1).await.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn a_clock_that_ran_ahead_does_not_keep_an_agent_forever() {
    let mut early = idle(1, "coder");
    early.idle_since = Some(9_000_000.0);
    let fx = Fixture::new(5, vec![early]).await;
    sweep(&fx.repo).await.unwrap();
    assert_eq!(fx.slot(1).await.idle_since, Some(1_000.0));
}

#[tokio::test]
async fn agents_whose_work_is_over_become_idle() {
    let mut visiting = slot(1, "coder", SlotStatus::WakingUp, None);
    visiting.heartbeat_at = Some(1_000.0);
    let mut finished = slot(2, "coder", SlotStatus::WakingUp, Some(TASK));
    finished.heartbeat_at = Some(1_000.0);
    let mut ideas = slot(3, "planner", SlotStatus::Working, Some("idea-1"));
    ideas.heartbeat_at = Some(1_000.0);
    let fx = Fixture::new(5, vec![visiting, finished, ideas]).await;
    fx.repo.put(task(TaskStatus::Merged)).await.unwrap();

    fx.pass(VISIT_SECS);
    sweep(&fx.repo).await.unwrap();
    assert_eq!(fx.slot(1).await.status, SlotStatus::WakingUp);

    fx.pass(1.0);
    sweep(&fx.repo).await.unwrap();
    assert_eq!(fx.slot(1).await.status, SlotStatus::IdlePub);
    let finished = fx.slot(2).await;
    assert_eq!(finished.status, SlotStatus::IdlePub);
    assert_eq!(finished.last_task.as_deref(), Some(TASK));
    assert_eq!(fx.slot(3).await.status, SlotStatus::Working);

    fx.pass(DESPAWN_AFTER_SECS);
    sweep(&fx.repo).await.unwrap();
    assert_eq!(fx.slot(3).await.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn an_agent_working_on_a_task_is_left_alone_however_long_it_takes() {
    let mut coding = slot(1, "coder", SlotStatus::Working, Some(TASK));
    coding.heartbeat_at = Some(1.0);
    let mut starting = slot(2, "coder", SlotStatus::WakingUp, Some(TASK));
    starting.heartbeat_at = Some(1.0);
    let fx = Fixture::new(5, vec![coding, starting]).await;
    fx.repo.put(task(TaskStatus::Queued)).await.unwrap();
    fx.pass(DESPAWN_AFTER_SECS * 10.0);
    sweep(&fx.repo).await.unwrap();
    assert_eq!(fx.slot(1).await.status, SlotStatus::Working);
    assert_eq!(fx.slot(2).await.status, SlotStatus::WakingUp);
}

#[tokio::test]
async fn a_task_claimed_as_the_sweep_runs_is_never_lost() {
    for _ in 0..25 {
        let mut waiting = idle(1, "coder");
        waiting.idle_since = Some(1.0);
        let fx = Fixture::new(1, vec![waiting]).await;
        let other = Repo::new(fx.repo.db().clone());
        let (despawned, staffed) = tokio::join!(
            sweep(&fx.repo),
            staff(&other, "planning: plan", SlotRole::Coder)
        );
        despawned.unwrap();
        let agent = staffed.unwrap().expect("the slot was free");
        let stored = fx.slot(agent.slot_index).await;
        assert_eq!(stored.status, SlotStatus::Working);
        assert_eq!(stored.current_task.as_deref(), Some("planning: plan"));
        assert_eq!(stored.idle_since, None);
    }
}

#[tokio::test]
async fn a_task_goes_to_an_idle_agent_then_a_despawned_one_then_a_new_one() {
    let mut away = slot(1, "coder", SlotStatus::TerminatedQuarters, None);
    away.despawned_at = Some(10.0);
    let fx = Fixture::new(5, vec![away, idle(2, "coder"), idle(3, "reviewer")]).await;

    let first = staff(&fx.repo, "t-1", SlotRole::Coder)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.slot_index, 2, "the idle coder");
    let second = staff(&fx.repo, "t-2", SlotRole::Coder)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.slot_index, 1, "the despawned coder");
    assert_eq!(second.despawned_at, None);
    let third = staff(&fx.repo, "t-3", SlotRole::Coder)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((third.slot_index, third.role), (4, Some(SlotRole::Coder)));
    assert_eq!(
        (third.cli, third.model),
        (None, None),
        "the role's own model"
    );
    assert_eq!(fx.slot(4).await.current_task.as_deref(), Some("t-3"));
    assert_eq!(fx.audited("foundry.agent.called_back").await, 1);
    assert_eq!(fx.audited("foundry.agent.spawn").await, 1);
}

#[tokio::test]
async fn an_agent_the_user_dismissed_stays_dismissed() {
    let dismissed = slot(1, "coder", SlotStatus::TerminatedQuarters, None);
    let fx = Fixture::new(5, vec![dismissed]).await;
    let agent = staff(&fx.repo, "t-1", SlotRole::Coder)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.slot_index, 2);
    assert_eq!(fx.slot(1).await.status, SlotStatus::TerminatedQuarters);
}

#[tokio::test]
async fn a_full_fortress_waits_until_an_agent_finishes() {
    let fx = Fixture::new(
        2,
        vec![
            slot(0, "orchestrator", SlotStatus::Working, None),
            busy(1, "coder"),
            busy(2, "coder"),
            idle(3, "reviewer"),
        ],
    )
    .await;
    assert!(
        staff(&fx.repo, "t-1", SlotRole::Reviewer)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fx.slot(0).await.bubble.as_deref(), Some(WAITING_NOTE));
    for index in [1, 2] {
        assert_eq!(
            fx.slot(index).await.status,
            SlotStatus::Working,
            "nobody is stopped"
        );
    }

    fx.repo
        .update::<AgentSlot>("slot-1", |slot| {
            slot.status = SlotStatus::IdlePub;
            slot.current_task = None;
        })
        .await
        .unwrap();
    let agent = staff(&fx.repo, "t-1", SlotRole::Reviewer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.slot_index, 3);
    assert_eq!(fx.slot(0).await.bubble, None);
}

#[tokio::test]
async fn the_waiting_note_goes_once_an_agent_is_done() {
    let fx = Fixture::new(
        1,
        vec![
            slot(0, "orchestrator", SlotStatus::Working, None),
            slot(1, "coder", SlotStatus::Working, Some("t-1")),
        ],
    )
    .await;
    assert!(
        staff(&fx.repo, "t-2", SlotRole::Reviewer)
            .await
            .unwrap()
            .is_none()
    );
    let note = async || fx.slot(0).await.bubble;
    sweep(&fx.repo).await.unwrap();
    assert_eq!(note().await.as_deref(), Some(WAITING_NOTE));

    fx.repo
        .update::<AgentSlot>("slot-1", |slot| {
            slot.status = SlotStatus::IdlePub;
            slot.current_task = None;
        })
        .await
        .unwrap();
    sweep(&fx.repo).await.unwrap();
    assert_eq!(note().await, None);
}

#[tokio::test]
async fn nobody_takes_over_the_work_a_hotfix_is_pausing() {
    let paused = slot(1, "coder", SlotStatus::PausedHotfix, None);
    let fx = Fixture::new(5, vec![paused, idle(2, "coder")]).await;
    assert!(
        staff(&fx.repo, "t-1", SlotRole::Coder)
            .await
            .unwrap()
            .is_none()
    );

    fx.repo
        .update::<FactoryState>(FACTORY_STATE_ID, |state| {
            state.status = FactoryStatus::HotfixPreempt;
        })
        .await
        .unwrap();
    let agent = staff(&fx.repo, "hf-1/t-001", SlotRole::Coder)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.slot_index, 1, "the hotfix takes the slot it paused");
}

#[tokio::test]
async fn processes_racing_for_the_last_slot_never_pass_the_limit() {
    for _ in 0..10 {
        let fx = Fixture::new(3, vec![busy(1, "coder"), busy(2, "coder")]).await;
        let mut racers = tokio::task::JoinSet::new();
        for racer in 0..6 {
            let process = Repo::new(fx.repo.db().clone());
            racers.spawn(async move {
                staff(&process, &format!("t-{racer}"), SlotRole::Coder)
                    .await
                    .unwrap()
                    .is_some()
            });
        }
        let won = racers
            .join_all()
            .await
            .into_iter()
            .filter(|won| *won)
            .count();
        assert_eq!(won, 1);
        let slots: Vec<AgentSlot> = fx.repo.list().await.unwrap();
        assert_eq!(slots.len(), 3);
    }
}

#[tokio::test]
async fn the_spawn_tool_counts_only_busy_agents_against_the_limit() {
    let mut roster: Vec<AgentSlot> = (1..7).map(|index| idle(index, "reviewer")).collect();
    roster.push(slot(0, "orchestrator", SlotStatus::Working, None));
    let fx = Fixture::new(1, roster).await;
    let args = json!({ "cli": "claude", "role": "coder" });
    let spawned = fx.call("foundry_agent_spawn", args.clone()).await;
    assert_eq!(spawned["agent"]["slot_index"], 7, "{spawned}");
    let denied = fx.call("foundry_agent_spawn", args).await;
    assert_eq!(denied["error"], "max_workers_reached");
    assert_eq!(denied["active"], 1);
}

#[tokio::test]
async fn the_spawn_tool_points_at_an_agent_that_can_do_the_work_instead() {
    let mut away = slot(2, "reviewer", SlotStatus::TerminatedQuarters, None);
    away.despawned_at = Some(10.0);
    let fx = Fixture::new(5, vec![idle(1, "coder"), away]).await;
    let requests = [
        (json!({ "cli": "claude", "role": "coder" }), "slot-1"),
        (
            json!({ "cli": "claude", "role": "coder", "id": "mine", "task_id": TASK }),
            "slot-1",
        ),
        (json!({ "cli": "claude", "role": "reviewer" }), "slot-2"),
    ];
    for (request, agent) in requests {
        let refused = fx.call("foundry_agent_spawn", request.clone()).await;
        assert_eq!(refused["error"], "agent_available", "{request}");
        assert_eq!(refused["agent"], agent, "{request}");
    }
    let spawned = fx
        .call(
            "foundry_agent_spawn",
            json!({ "cli": "claude", "role": "integrator" }),
        )
        .await;
    assert_eq!(spawned["agent"]["slot_index"], 3, "{spawned}");
}

#[tokio::test]
async fn dispatching_a_task_wakes_the_agent_for_the_supervisor() {
    let fx = Fixture::new(1, vec![idle(1, "coder"), idle(2, "coder")]).await;
    fx.repo.put(task(TaskStatus::Queued)).await.unwrap();
    let mut second = task(TaskStatus::Queued);
    second.id = "p-001-demo/t-002".into();
    second.code = "t-002".into();
    fx.repo.put(second).await.unwrap();
    let sent = fx
        .call(
            "foundry_agent_dispatch",
            json!({ "target": "slot-1", "room": "BASTION", "task_id": TASK }),
        )
        .await;
    assert_eq!(sent["dispatched"][0]["status"], "WAKING_UP", "{sent}");
    let full = fx
        .call(
            "foundry_agent_dispatch",
            json!({ "target": "slot-2", "room": "BASTION", "task_id": "p-001-demo/t-002" }),
        )
        .await;
    assert_eq!(full["error"], "max_workers_reached", "{full}");
    assert_eq!(fx.slot(2).await.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn a_refused_dispatch_never_records_a_secret_or_control_characters() {
    let fx = Fixture::new(1, vec![idle(1, "coder")]).await;
    let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    let target = format!("{key}\u{1b}[2J");
    let refused = fx
        .call(
            "foundry_agent_dispatch",
            json!({ "target": target, "room": "FORGE" }),
        )
        .await;
    assert_eq!(refused["error"], "not_found");
    let rows: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    let stored = serde_json::to_string(&rows).unwrap();
    assert!(stored.contains("foundry.agent.dispatch_denied"));
    assert!(!stored.contains(key) && !stored.contains("[2J"), "{stored}");
}

#[tokio::test]
async fn despawning_by_hand_is_a_dismissal() {
    let mut away = slot(1, "coder", SlotStatus::TerminatedQuarters, None);
    away.despawned_at = Some(10.0);
    let fx = Fixture::new(5, vec![away]).await;
    fx.call("foundry_agent_despawn", json!({ "target": "slot-1" }))
        .await;
    assert_eq!(fx.slot(1).await.despawned_at, None);
}

#[tokio::test]
async fn despawn_guards_working_slots_and_restricts_force_to_user() {
    let fx = Fixture::new(5, vec![busy(1, "coder")]).await;

    let missing = fx
        .call("foundry_agent_despawn", json!({ "target": "slot-99" }))
        .await;
    assert_eq!(missing["error"], "not_found");

    let refused = fx
        .call("foundry_agent_despawn", json!({ "target": "slot-1" }))
        .await;
    assert_eq!(refused["error"], "busy");
    assert_eq!(fx.slot(1).await.status, SlotStatus::Working);

    let agent_force = fx
        .call(
            "foundry_agent_despawn",
            json!({ "target": "slot-1", "force": true }),
        )
        .await;
    assert_eq!(agent_force["error"], "user_confirmation_required");
    assert_eq!(fx.slot(1).await.status, SlotStatus::Working);
    assert_eq!(fx.audited("foundry.agent.despawn_denied").await, 3);

    let user = Actor {
        kind: ActorKind::User,
        id: "user".into(),
    };
    let forced = fx
        .call_as(
            user,
            "foundry_agent_despawn",
            json!({ "target": "slot-1", "force": true, "reason": "stop" }),
        )
        .await;
    assert_eq!(forced["agent"]["status"], "TERMINATED_QUARTERS", "{forced}");
    assert_eq!(fx.slot(1).await.status, SlotStatus::TerminatedQuarters);
    assert_eq!(fx.audited("foundry.agent.despawn").await, 1);
}

#[tokio::test]
async fn despawn_guards_waking_and_paused_hotfix_and_dispatch_rejects_non_queued() {
    let fx = Fixture::new(
        5,
        vec![
            slot(1, "coder", SlotStatus::WakingUp, Some(TASK)),
            slot(2, "coder", SlotStatus::PausedHotfix, Some(TASK)),
            idle(3, "coder"),
        ],
    )
    .await;
    fx.repo.put(task(TaskStatus::Coding)).await.unwrap();

    let waking = fx
        .call("foundry_agent_despawn", json!({ "target": "slot-1" }))
        .await;
    assert_eq!(waking["error"], "busy", "{waking}");

    let paused = fx
        .call("foundry_agent_despawn", json!({ "target": "slot-2" }))
        .await;
    assert_eq!(paused["error"], "busy", "{paused}");

    let non_queued = fx
        .call(
            "foundry_agent_dispatch",
            json!({ "target": "slot-3", "room": "FORGE", "task_id": TASK }),
        )
        .await;
    assert_eq!(non_queued["error"], "task_not_queued", "{non_queued}");
    assert_eq!(fx.slot(3).await.status, SlotStatus::IdlePub);
}
