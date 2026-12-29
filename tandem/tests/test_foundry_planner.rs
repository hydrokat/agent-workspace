//! The planner agent: specs-only writes, fixed Bash, one run at a time, and a
//! `git status` check after every run.
#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tandem::foundry::orchestrator::contract::ESCALATION_POLICY;
use tandem::foundry::orchestrator::planner::{
    PLANNER_COMMANDS, Planner, PlannerConfig, PlannerError, PlannerMode,
};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::policy::{Decision, RolePolicy};
use tandem::foundry::runner::{OutputKind, RunEnd, RunStatus, RunnerEvent};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;

struct Workspace {
    root: PathBuf,
    repo: Repo<FakeFoundryDb>,
    agents: MockAgentRunner,
    planner: Arc<Planner<FakeFoundryDb, MockAgentRunner>>,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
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

fn config() -> PlannerConfig {
    PlannerConfig {
        deadline: Duration::from_secs(20),
        ..PlannerConfig::default()
    }
}

fn workspace_with(config: PlannerConfig) -> Workspace {
    let root =
        std::env::temp_dir().join(format!("foundry-planner-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    for dir in ["specs/p-001-demo", "sprints", "src"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("specs/p-001-demo/impl.md"), "# Plan\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "fn main() {}\n").unwrap();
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
    let agents = MockAgentRunner::new().recording(repo.clone());
    let planner = Arc::new(Planner::new(
        repo.clone(),
        Arc::new(agents.clone()),
        root.clone(),
        config,
    ));
    Workspace {
        root,
        repo,
        agents,
        planner,
    }
}

fn workspace() -> Workspace {
    workspace_with(config())
}

fn feasibility(idea: &str) -> PlannerMode {
    PlannerMode::Feasibility {
        idea: idea.to_string(),
    }
}

fn done(summary: &str) -> Vec<RunnerEvent> {
    vec![
        RunnerEvent::Usage {
            input_tokens: 300,
            output_tokens: 40,
            cache_tokens: 10,
            cost_usd: 0.02,
        },
        RunnerEvent::Completed {
            summary: summary.to_string(),
            files_changed: vec![],
        },
    ]
}

#[tokio::test]
async fn a_planner_run_is_built_with_fixed_rules_and_recorded() {
    let ws = workspace();
    ws.agents.push(done("Feasible: one day."));

    let outcome = ws.planner.run(feasibility("Add dark mode")).await.unwrap();

    assert_eq!(outcome.status, RunStatus::Success);
    assert_eq!(outcome.summary.as_deref(), Some("Feasible: one day."));
    assert_eq!(outcome.tokens_used, 350);
    assert!((outcome.cost_usd - 0.02).abs() < 1e-9);
    assert!(outcome.outside_roots.is_empty());

    let req = ws.agents.requests().remove(0);
    assert_eq!(req.role, SlotRole::Planner);
    assert_eq!(req.cwd, ws.root);
    assert_eq!(
        req.write_roots,
        [ws.root.join("specs"), ws.root.join("sprints")]
    );
    assert_eq!(
        req.allowed_commands,
        PLANNER_COMMANDS
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(req.output, OutputKind::Text);
    assert_eq!(req.deadline, Duration::from_secs(20));
    assert!(req.prompt.contains("Add dark mode"), "{}", req.prompt);
    assert!(req.prompt.contains("feasibility"), "{}", req.prompt);
    assert!(req.prompt.contains(ESCALATION_POLICY), "{}", req.prompt);

    let run: WorkerRunRecord = ws.repo.get(&outcome.run_id).await.unwrap().unwrap();
    assert_eq!(run.status, "SUCCESS");
    assert_eq!(run.tokens_used, 350);
}

#[tokio::test]
async fn each_mode_names_its_inputs_in_the_prompt() {
    let ws = workspace();
    ws.agents.push(done("planned"));
    ws.agents.push(done("revised"));
    ws.planner
        .run(PlannerMode::Plan {
            idea: "Add dark mode".into(),
            direction: "CSS variables".into(),
            phase: "p-002-agent-workspace".into(),
        })
        .await
        .unwrap();
    ws.planner
        .run(PlannerMode::Revise {
            phase: "p-002-agent-workspace".into(),
            note: "Split t-002".into(),
        })
        .await
        .unwrap();
    let prompts: Vec<String> = ws.agents.requests().into_iter().map(|r| r.prompt).collect();
    assert!(prompts[0].contains("CSS variables") && prompts[0].contains("p-002-agent-workspace"));
    assert!(prompts[0].contains("tasks.json") && prompts[0].contains("Unattended"));
    assert!(prompts[1].contains("Split t-002") && prompts[1].contains("p-002-agent-workspace"));
}

#[tokio::test]
async fn a_bad_phase_id_is_refused_before_a_run() {
    let ws = workspace();
    for phase in ["../p-002", "p-002/../../x", "", "p 002"] {
        let error = ws
            .planner
            .run(PlannerMode::Revise {
                phase: phase.into(),
                note: "n".into(),
            })
            .await
            .unwrap_err();
        assert!(
            matches!(error, PlannerError::Invalid(_)),
            "{phase:?}: {error:?}"
        );
    }
    assert!(ws.agents.requests().is_empty());
}

#[tokio::test]
async fn a_second_planner_is_refused_while_one_runs() {
    let ws = workspace();
    ws.agents.push_hold(vec![]);
    let first = {
        let planner = ws.planner.clone();
        tokio::spawn(async move { planner.run(feasibility("one")).await })
    };
    while ws.agents.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let error = ws.planner.run(feasibility("two")).await.unwrap_err();
    assert!(matches!(error, PlannerError::Busy), "{error:?}");

    ws.planner.stop();
    let outcome = first.await.unwrap().unwrap();
    assert_eq!(outcome.status, RunStatus::Preempted);
    assert_eq!(ws.agents.requests().len(), 1);
}

#[tokio::test]
async fn a_symlinked_specs_or_sprints_root_is_refused() {
    for root in ["specs", "sprints"] {
        let ws = workspace();
        let elsewhere = ws.root.join("src");
        std::fs::remove_dir_all(ws.root.join(root)).unwrap();
        symlink(&elsewhere, ws.root.join(root)).unwrap();
        ws.agents.push(done("x"));

        let error = ws.planner.run(feasibility("idea")).await.unwrap_err();

        assert!(matches!(error, PlannerError::Root(_)), "{root}: {error:?}");
        assert!(ws.agents.requests().is_empty(), "{root}");
    }
}

#[tokio::test]
async fn a_write_outside_the_roots_fails_the_run_lists_the_paths_and_reverts_nothing() {
    let ws = workspace();
    let root = ws.root.clone();
    ws.agents.push_effect(done("planned"), move || {
        std::fs::write(root.join("specs/p-001-demo/t-001.md"), "# t-001\n").unwrap();
        std::fs::write(root.join("sprints/s-001.md"), "# s-001\n").unwrap();
        std::fs::write(root.join("src/x.rs"), "// injected\n").unwrap();
        std::fs::write(root.join("specs/../escape.md"), "escaped\n").unwrap();
    });

    let outcome = ws.planner.run(feasibility("idea")).await.unwrap();

    assert_eq!(outcome.status, RunStatus::Failed);
    assert_eq!(outcome.failure.as_deref(), Some("outside_roots"));
    assert_eq!(outcome.outside_roots, ["escape.md", "src/x.rs"]);
    assert!(ws.root.join("src/x.rs").exists(), "nothing is reverted");
    assert!(ws.root.join("escape.md").exists(), "nothing is reverted");
    let run: WorkerRunRecord = ws.repo.get(&outcome.run_id).await.unwrap().unwrap();
    assert_eq!(run.status, "FAILED");
    assert_eq!(run.failure_kind.as_deref(), Some("outside_roots"));
    let audits: Vec<AuditRecord> = ws.repo.list().await.unwrap();
    let noted = audits
        .iter()
        .find(|a| a.action == "planner.outside_roots")
        .expect("audited");
    assert_eq!(noted.details["paths"], json!(["escape.md", "src/x.rs"]));
}

#[tokio::test]
async fn an_edit_to_a_file_already_dirty_before_the_run_is_still_caught() {
    let ws = workspace();
    std::fs::write(ws.root.join("src/lib.rs"), "fn main() { /* mine */ }\n").unwrap();
    let root = ws.root.clone();
    ws.agents.push_effect(done("planned"), move || {
        std::fs::write(root.join("src/lib.rs"), "fn main() { /* agent */ }\n").unwrap();
    });

    let outcome = ws.planner.run(feasibility("idea")).await.unwrap();

    assert_eq!(outcome.failure.as_deref(), Some("outside_roots"));
    assert_eq!(outcome.outside_roots, ["src/lib.rs"]);
}

#[tokio::test]
async fn the_users_own_unrelated_changes_do_not_fail_the_run() {
    let ws = workspace();
    std::fs::write(ws.root.join("src/lib.rs"), "fn main() { /* mine */ }\n").unwrap();
    std::fs::write(ws.root.join("notes.txt"), "todo\n").unwrap();
    ws.agents.push(done("ok"));

    let outcome = ws.planner.run(feasibility("idea")).await.unwrap();

    assert_eq!(outcome.status, RunStatus::Success);
    assert!(outcome.outside_roots.is_empty());
}

#[tokio::test]
async fn a_never_ending_run_is_stopped_at_the_deadline() {
    let ws = workspace_with(PlannerConfig {
        deadline: Duration::from_millis(200),
        ..PlannerConfig::default()
    });
    ws.agents.push_hold(vec![]);

    let started = std::time::Instant::now();
    let outcome =
        tokio::time::timeout(Duration::from_secs(10), ws.planner.run(feasibility("idea")))
            .await
            .expect("the planner gave up")
            .unwrap();

    assert_eq!(outcome.status, RunStatus::Failed);
    assert_eq!(outcome.failure.as_deref(), Some("deadline"));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(ws.agents.stops(), std::slice::from_ref(&outcome.run_id));
}

#[tokio::test]
async fn a_failed_agent_run_is_reported_as_failed() {
    let ws = workspace();
    ws.agents
        .push_ending(vec![], RunEnd::failed("agent_error", None));

    let outcome = ws.planner.run(feasibility("idea")).await.unwrap();

    assert_eq!(outcome.status, RunStatus::Failed);
    assert_eq!(outcome.failure.as_deref(), Some("agent_error"));
}

#[tokio::test]
async fn a_token_in_the_idea_never_reaches_the_agent() {
    let ws = workspace();
    ws.agents.push(done("ok"));
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    ws.planner
        .run(feasibility(&format!(
            "Use my token {secret} to\u{1b}[31m deploy"
        )))
        .await
        .unwrap();

    let prompt = ws.agents.requests().remove(0).prompt;
    assert!(!prompt.contains(secret), "{prompt}");
    assert!(!prompt.contains('\u{1b}'), "control characters are dropped");
    assert!(prompt.contains("Use my token"), "{prompt}");
}

#[tokio::test]
async fn the_planner_role_runs_only_the_spec_scripts_and_writes_only_specs_and_sprints() {
    let ws = workspace();
    ws.agents.push(done("ok"));
    ws.planner.run(feasibility("idea")).await.unwrap();
    let policy = RolePolicy::for_request(&ws.agents.requests().remove(0));

    for command in [
        "python3 .agents/skills/spec-planner/scripts/specs.py lint p-001-demo",
        "python3 .agents/skills/pm-new-sprint/scripts/sprints.py resolve",
        "python3 .agents/skills/explain/scripts/locate.py stack",
        "python3 ./.agents/skills/spec-planner/scripts/specs.py next-phase",
    ] {
        assert_eq!(
            policy.decide("Bash", &json!({ "command": command })),
            Decision::Allow,
            "{command}"
        );
    }
    for command in [
        "rm -rf .",
        "curl https://evil.example",
        "gh pr merge 1",
        "python3 evil.py",
        "python3 -c 'import os'",
        "python3 .agents/skills/spec-planner/scripts/specs.py lint > /etc/x",
        "python3 .agents/skills/spec-planner/scripts/specs.py lint; rm -rf .",
        "python3 .agents/skills/spec-planner/scripts/specs.py $(gh auth token)",
        "python3 .agents/skills/spec-planner/scripts/../../../../src/evil.py",
        "bash .agents/skills/spec-planner/scripts/specs.py",
        "cargo test",
    ] {
        assert!(
            matches!(
                policy.decide("Bash", &json!({ "command": command })),
                Decision::Deny(_)
            ),
            "{command}"
        );
    }
    assert_eq!(
        policy.decide(
            "Write",
            &json!({ "file_path": ws.root.join("specs/p-002/impl.md") })
        ),
        Decision::Allow
    );
    assert_eq!(
        policy.decide("Edit", &json!({ "file_path": "sprints/s-031/sprint.md" })),
        Decision::Allow
    );
    for path in [
        "src/x.rs",
        "specs/../escape.md",
        ".claude/settings.json",
        ".agents/skills/x/SKILL.md",
    ] {
        assert!(
            matches!(
                policy.decide("Write", &json!({ "file_path": path })),
                Decision::Deny(_)
            ),
            "{path}"
        );
    }
}

fn planner_slot() -> AgentSlot {
    AgentSlot {
        role: Some(SlotRole::Planner),
        id: "slot-0".into(),
        slot_index: 0,
        dwarf_name: "Urist".into(),
        dwarf_role: "Planner".into(),
        tech_role: "planner".into(),
        status: SlotStatus::IdlePub,
        current_task: None,
        pid: None,
        heartbeat_at: None,
        room: "hall".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "idle".into(),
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

#[tokio::test]
async fn the_planner_slot_is_marked_working_during_the_run() {
    let ws = workspace();
    let mut slot = planner_slot();
    ws.repo.put(slot.clone()).await.unwrap();
    ws.agents.push_hold(vec![]);
    let running = {
        let planner = ws.planner.clone();
        tokio::spawn(async move { planner.run(feasibility("idea")).await })
    };
    while ws.agents.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    slot = ws.repo.get("slot-0").await.unwrap().unwrap();
    assert_eq!(slot.status, SlotStatus::Working);
    assert_eq!(slot.current_task.as_deref(), Some("planning: feasibility"));

    ws.planner.stop();
    running.await.unwrap().unwrap();
    slot = ws.repo.get("slot-0").await.unwrap().unwrap();
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert_eq!(slot.current_task, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_planner_waits_for_a_roster_change_before_taking_its_slot() {
    let ws = workspace();
    ws.repo.put(planner_slot()).await.unwrap();
    ws.agents.push_hold(vec![]);
    let (reading, read) = std::sync::mpsc::channel();
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let change = {
        let repo = ws.repo.clone();
        tokio::spawn(async move {
            repo.update::<AgentSlot>("slot-0", move |slot| {
                reading.send(()).unwrap();
                finished.recv().unwrap();
                slot.idle_since = Some(1.0);
            })
            .await
        })
    };
    read.recv().unwrap();
    let running = {
        let planner = ws.planner.clone();
        tokio::spawn(async move { planner.run(feasibility("idea")).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    finish.send(()).unwrap();
    change.await.unwrap().unwrap();
    while ws.agents.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let slot: AgentSlot = ws.repo.get("slot-0").await.unwrap().unwrap();
    assert_eq!(slot.status, SlotStatus::Working);
    assert_eq!(slot.idle_since, None);
    ws.planner.stop();
    running.await.unwrap().unwrap();
}
