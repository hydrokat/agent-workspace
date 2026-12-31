//! The delivery loop end to end, offline: the supervisor starts a coder on a ready
//! task, and the loop runs the host checks, pushes to a real bare remote, opens a
//! request on `MockForge`, has it reviewed and waits for CI, until the request is
//! ready for the user's `/merge`. It never merges.
#![cfg(unix)]

#[path = "common/antigravity_e2e.rs"]
mod antigravity;
#[path = "common/foundry_e2e.rs"]
mod foundry_e2e;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use foundry_e2e::*;
use tandem::foundry::config::StagingSettings;
use tandem::foundry::forge::Check;
use tandem::foundry::forge::ReviewVerdict as PostedVerdict;
use tandem::foundry::forge::mock::ForgeCall;
use tandem::foundry::forge::{MergeState, Mergeable, ReviewDecision};
use tandem::foundry::git::GitManager;
use tandem::foundry::git::worktrees::{SystemGit, WorktreeManager};
use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::orchestrator::build_gate::{BuildGate, BuildStep};
use tandem::foundry::orchestrator::cleanup::{Cleaner, CleanupRequest, CleanupTarget};
use tandem::foundry::orchestrator::intake::{Assessment, IdeaIntake};
use tandem::foundry::orchestrator::merge::{MergeProbe, Readiness, record_merged};
use tandem::foundry::orchestrator::plan_review::{PlanResult, PlanReview};
use tandem::foundry::orchestrator::planner::{Planner, PlannerConfig};
use tandem::foundry::orchestrator::preempt::{PreemptConfig, Preemptor};
use tandem::foundry::orchestrator::recovery::Recovery;
use tandem::foundry::orchestrator::verify::{Verified, VerifyGate};
use tandem::foundry::runner::mock::MockAgentRunner;
use tandem::foundry::runner::session::WorkerRunner;
use tandem::foundry::runner::{AgentRunner, RunEnd, RunnerEvent};
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::prs::{CiStatus, CliRun, CliRunner};

const REPORT: &str = "# Feasibility: greetings\n<!-- feasibility: {\"verdict\": \"feasible\", \"effort\": \"S\", \"recommended\": \"A\", \"unknowns\": 0} -->\n\n**Verdict**: Feasible — two functions\n**Effort**: S — small\n\n## Approaches\n| | Approach | Pros | Cons | Effort |\n|---|---|---|---|---|\n| A (Recommended) | Two functions | a | b | S |\n\n## Risks & regressions\n- none known\n";
const PHASE: &str = "p-001-greetings";

/// The planner's spec: two tasks that touch nothing of each other's.
fn write_plan(root: &Path) {
    let dir = root.join("specs").join(PHASE);
    fs::create_dir_all(&dir).unwrap();
    let tasks = [
        ("t-001", "Add the greeting", "src/a.rs"),
        ("t-002", "Add the farewell", "src/b.rs"),
    ];
    let mut plan = String::from("# Implementation Plan: Greetings\n\n## Tasks\n");
    let mut manifest = Vec::new();
    for (code, title, path) in tasks {
        plan.push_str(&format!("- [ ] {code}: [New Feature] {title}\n"));
        let body = format!(
            "# {code}: {title}\n\n## Objectives\n- [ ] do it\n\n## Affected Paths\n- `{path}`\n\n\
             ## Depends On\n- None\n\n## Status\n- [ ] Pending\n"
        );
        fs::write(dir.join(format!("{code}.md")), body).unwrap();
        manifest.push(serde_json::json!({
            "code": code, "title": title, "owned_paths": [path],
            "depends_on": [], "verify_cmd": null
        }));
    }
    plan.push_str("\n## Open Questions\n- None\n");
    fs::write(dir.join("impl.md"), plan).unwrap();
    let manifest = serde_json::json!({ "tasks": manifest });
    fs::write(dir.join("tasks.json"), manifest.to_string()).unwrap();
}

/// `gh`, as far as `/merge` uses it: it reads a request's head and merges its
/// branch into the remote's `trunk`, through a clone of its own.
fn gh(root: PathBuf, pulls: Vec<PullRequestRecord>) -> CliRunner {
    Arc::new(move |_, args: &[String]| {
        let number: u64 = args[2].parse().unwrap();
        let pull = pulls.iter().find(|p| p.pr_number == number).unwrap();
        let stdout = match args[1].as_str() {
            "view" => serde_json::json!({
                "headRefOid": pull.head_sha, "state": "OPEN", "isDraft": false
            })
            .to_string(),
            "merge" => {
                let clone = root.join("merger");
                if !clone.exists() {
                    git(&root, &["clone", "-q", "remote.git", "merger"]);
                }
                git(&clone, &["fetch", "-q", "origin"]);
                git(&clone, &["reset", "-q", "--hard", "origin/trunk"]);
                git(
                    &clone,
                    &["merge", "-q", "--no-ff", "-m", "merge", &pull.head_sha],
                );
                git(&clone, &["push", "-q", "origin", "trunk"]);
                String::new()
            }
            other => panic!("unexpected gh {other}: {args:?}"),
        };
        Ok(CliRun {
            code: 0,
            stdout,
            stderr: String::new(),
        })
    })
}

/// A rig whose workspace is a repository and knows its code by a forge URL.
async fn forge_rig() -> Rig {
    let rig = Rig::empty(ScriptedChecks::default()).await;
    let root = rig.root.clone();
    let code = root.join("code");
    // The dashboard knows the repository by a forge URL; pushes stay on disk.
    let remote = root.join("remote.git");
    git(
        &code,
        &["remote", "set-url", "origin", "https://github.com/o/r.git"],
    );
    git(
        &code,
        &["config", "remote.origin.pushurl", remote.to_str().unwrap()],
    );
    git(&code, &["config", "protocol.https.allow", "never"]);
    for dir in ["specs/feasibility", "sprints", "codebase-symlinks"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::os::unix::fs::symlink(&code, root.join("codebase-symlinks/code")).unwrap();
    let ignored = "code/\nremote.git/\nmerger/\n.factory/\ncodebase-symlinks/\n";
    fs::write(root.join(".gitignore"), ignored).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-qm", "init"]);
    rig
}

/// From an idea to a sprint that is building, with `runner` as the planner's agent.
async fn plan_and_build<R: AgentRunner + 'static>(rig: &Rig, runner: Arc<R>) {
    let (root, user) = (rig.root.clone(), user());
    let sync = Arc::new(MarkdownSync::new(rig.repo.clone(), &root));
    let orchestrator = Arc::new(Orchestrator::new(rig.repo.clone(), sync.clone()));
    let planner = Arc::new(Planner::new(
        rig.repo.clone(),
        runner,
        root.clone(),
        PlannerConfig::default(),
    ));
    let intake = IdeaIntake::new(
        rig.repo.clone(),
        orchestrator.clone(),
        planner.clone(),
        root.clone(),
    );
    intake.submit("add greetings", &user).await.unwrap();
    let assessed = intake.drain().await.unwrap();
    assert!(
        !matches!(assessed[..], [Assessment::Failed { .. }]),
        "{assessed:?}"
    );
    intake
        .choose("I#1", "Two functions (recommended)", &user)
        .await
        .unwrap();
    let review = PlanReview::new(
        rig.repo.clone(),
        orchestrator.clone(),
        planner,
        sync.clone(),
        root.clone(),
    )
    .with_lint(Arc::new(|_, _| Ok(())));
    let planned = review.plan("idea-1").await.unwrap();
    assert!(matches!(planned, PlanResult::Ready { .. }), "{planned:?}");

    let build = BuildGate::new(
        rig.repo.clone(),
        orchestrator.clone(),
        sync.clone(),
        root.clone(),
    )
    .with_sprint_tool(Arc::new(|root: &Path, _change| {
        let dir = root.join("sprints").join(SPRINT);
        fs::create_dir_all(&dir).unwrap();
        let text = format!(
            "# Sprint {SPRINT}\n\n## Metadata\n- **Sprint**: {SPRINT}\n- **Status**: open\n\n\
             ## Prioritized Scope (MoSCoW & RICE)\n\n| Phase | MoSCoW |\n|---|---|\n| {PHASE} | Must Have |\n"
        );
        fs::write(dir.join("sprint.md"), text).unwrap();
        Ok(serde_json::json!({ "sprint": SPRINT }))
    }));
    let BuildStep::Offered { question, .. } = build.build(None, &user).await.unwrap() else {
        panic!("a plan in no sprint is offered one")
    };
    let card: QuestionRecord = rig.repo.get(&question).await.unwrap().unwrap();
    let step = build
        .settle(&question, &card.options[0], &user)
        .await
        .unwrap();
    assert!(matches!(step, Some(BuildStep::Built { .. })), "{step:?}");
}

/// The dashboard on the rig's open requests, which the forge calls mergeable.
async fn merge_desk(rig: &Rig) -> (Executor<FakeFoundryDb>, Vec<PullRequestRecord>) {
    let root = rig.root.clone();
    let sync = Arc::new(MarkdownSync::new(rig.repo.clone(), &root));
    let pulls: Vec<PullRequestRecord> = rig.repo.list().await.unwrap();
    for pull in &pulls {
        rig.forge.set_merge_state(
            pull.pr_number,
            MergeState {
                open: true,
                draft: false,
                mergeable: Mergeable::Yes,
                blocked: false,
                review: ReviewDecision::None,
                head_sha: pull.head_sha.clone(),
            },
        );
    }
    let probe: Arc<dyn MergeProbe> = rig.forge.clone();
    let runner = gh(root.clone(), pulls.clone());
    let executor = Executor::new(rig.repo.clone(), sync.clone(), root.clone())
        .with_env(Arc::new(env))
        .with_pane_role(Arc::new(|_| None))
        .with_probes(Arc::new(move |_, _| Some(probe.clone())))
        .with_merge_runner(Arc::new(move |_| runner.clone()));
    (executor, pulls)
}

/// Staging, then cleanup, after which nothing of the sprint is left behind.
async fn verify_and_clean(rig: &Rig) {
    let (root, code) = (rig.root.clone(), rig.root.join("code"));
    let sync = Arc::new(MarkdownSync::new(rig.repo.clone(), &root));
    let orchestrator = Arc::new(Orchestrator::new(rig.repo.clone(), sync.clone()));
    let gate = VerifyGate::new(
        rig.repo.clone(),
        orchestrator.clone(),
        sync,
        root.clone(),
        code.clone(),
        Some(StagingSettings {
            deploy_workflow: None,
            health_url: Some(healthy_server()),
            probe_argv: None,
            timeout_secs: 10,
        }),
    );
    let verified = gate.tick().await.unwrap();
    assert!(matches!(verified, Verified::Healthy { .. }), "{verified:?}");

    let (_, state) = Cleaner::new(
        orchestrator,
        rig.repo.clone(),
        LocalRemoteGit,
        code.clone(),
        root.join(".factory"),
        Arc::new(|| 2_000_000_000.0),
    )
    .with_base_branch("trunk".into())
    .cleanup(CleanupRequest {
        target: CleanupTarget::Sprint(SPRINT.into()),
        actor: Actor {
            kind: ActorKind::System,
            id: "orchestrator".into(),
        },
        waive_gates: false,
        current_job_started_at: None,
    })
    .await
    .unwrap();

    assert_eq!(state.status, FactoryStatus::Idle);
    rig.assert_no_leftovers();
}

/// The mock planner's feasibility run and its planning run.
fn script_planner(rig: &Rig) {
    let workspace = rig.root.clone();
    rig.agents.push_effect(vec![completed()], move || {
        fs::write(workspace.join("specs/feasibility/greetings.md"), REPORT).unwrap();
    });
    let workspace = rig.root.clone();
    rig.agents
        .push_effect(vec![completed()], move || write_plan(&workspace));
}

/// The user's `/merge` of each request.
async fn merge_each(executor: &Executor<FakeFoundryDb>, pulls: &[PullRequestRecord]) {
    for pull in pulls {
        let pr_id = pull.id.clone();
        let checked = executor
            .execute(Action::CheckMerge {
                pr_id: pr_id.clone(),
                force: false,
            })
            .await;
        let [
            Reply::MergeChecked {
                readiness: Readiness::Ready { evidence },
                ..
            },
        ] = checked.as_slice()
        else {
            panic!("{checked:?}")
        };
        let merged = executor
            .execute(Action::Merge {
                pr_id,
                evidence: evidence.clone(),
            })
            .await;
        assert!(matches!(merged.as_slice(), [Reply::Said(_)]), "{merged:?}");
    }
}

fn assert_on_trunk(rig: &Rig) {
    let remote = rig.root.join("remote.git");
    for file in ["src/a.rs", "src/b.rs"] {
        git(&remote, &["cat-file", "-e", &format!("trunk:{file}")]);
    }
}

#[tokio::test]
async fn e2e_happy_path_full_delivery() {
    let mut rig = forge_rig().await;
    script_planner(&rig);
    plan_and_build(&rig, Arc::new(rig.agents.clone())).await;

    // Both coders write their own file; a reviewer's checkout is left alone.
    for _ in 0..4 {
        let mut events = vec![completed()];
        events.extend(approve());
        rig.agents.push_effect_in(events, |checkout: &Path| {
            let name = checkout.file_name().unwrap().to_string_lossy().into_owned();
            for (task, file) in [("p-001-t-001", "a"), ("p-001-t-002", "b")] {
                if name == format!("{SPRINT}-{task}") {
                    fs::create_dir_all(checkout.join("src")).unwrap();
                    let text = format!("pub fn {file}() {{}}\n");
                    fs::write(checkout.join(format!("src/{file}.rs")), text).unwrap();
                }
            }
        });
    }
    rig.repo.put(slot(2, "backend")).await.unwrap();
    rig.coders = 2;
    rig.start();
    for task in [format!("{PHASE}/t-001"), format!("{PHASE}/t-002")] {
        rig.reaches(&task, TaskStatus::MergeReady).await;
    }
    assert!(rig.forge.merge_calls().is_empty(), "the loop never merges");
    rig.stop().await;

    let (executor, pulls) = merge_desk(&rig).await;
    assert_eq!(pulls.len(), 2, "{pulls:?}");
    merge_each(&executor, &pulls).await;
    assert_on_trunk(&rig);
    verify_and_clean(&rig).await;
}

#[test]
fn the_harness_passes_no_forge_token_on() {
    assert_eq!(env("GH_TOKEN"), None);
}

#[tokio::test]
async fn e2e_happy_path_stops_at_merge_ready_without_merging() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    let task = rig.settles(TaskStatus::MergeReady).await;
    assert_eq!(task.branch_name.as_deref(), Some(BRANCH));
    assert_eq!(rig.remote_file(), "pub fn hello() {}");
    assert_eq!(
        rig.checks.runs.lock().unwrap().len(),
        1,
        "checks run before the push"
    );

    let calls = rig.forge.calls();
    let created = calls
        .iter()
        .find_map(|c| match c {
            ForgeCall::CreatePr {
                head,
                base,
                title,
                draft,
                ..
            } => Some((head.clone(), base.clone(), title.clone(), *draft)),
            _ => None,
        })
        .expect("a request was opened");
    assert_eq!(created.0, BRANCH);
    assert_eq!(created.1, "trunk");
    assert!(created.2.contains("Add the greeting"), "{}", created.2);
    assert!(!created.3, "not a draft");
    assert!(rig.forge.merge_calls().is_empty(), "the loop never merges");

    let pulls: Vec<PullRequestRecord> = rig.repo.list().await.unwrap();
    let [pull] = &pulls[..] else {
        panic!("one request record: {pulls:?}")
    };
    assert_eq!(pull.task.as_deref(), Some(TASK));
    assert_eq!(pull.pr_number, 7);
    assert_eq!(pull.state, PrState::Open);
    assert_eq!(pull.review_status, "APPROVED");
    assert_eq!(pull.ci_status, "PASSED");
    let head = git(&rig.root.join("remote.git"), &["rev-parse", BRANCH]);
    assert_eq!(pull.head_sha, head, "approved and green at the pushed head");

    let cycles = rig.cycles().await;
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].verdict, ReviewVerdict::Pass);
    assert_eq!(cycles[0].head_sha, head);
    assert_eq!(cycles[0].reviewer_slot, Some(3));

    let cards: Vec<AgentMessageRecord> = rig.repo.list().await.unwrap();
    let card = cards
        .iter()
        .find(|m| m.kind == MessageKind::PrReady)
        .expect("a ready to merge card");
    assert_eq!(card.to_slot, 0);
    let text = card.payload["text"].as_str().unwrap();
    assert!(text.contains("/merge"), "{text}");
    assert!(text.contains("#7"), "{text}");

    let reviewer = &rig.prompts(SlotRole::Reviewer)[0];
    assert!(
        reviewer.contains("#7") && reviewer.contains(&head),
        "{reviewer}"
    );
    for index in [1, 3] {
        let slot = rig.slot(index).await;
        assert_eq!(slot.status, SlotStatus::IdlePub, "slot {index} is free");
        assert_eq!(slot.current_task, None);
    }

    let audit = rig.audit_actions().await;
    let audited_pushes = audit.iter().filter(|a| *a == "forge.push_branch").count();
    assert_eq!(
        audited_pushes,
        rig.pushes(),
        "every push is audited: {audit:?}"
    );
    assert!(
        audit.iter().any(|a| a == "delivery.merge_ready"),
        "{audit:?}"
    );
}

#[tokio::test]
async fn an_empty_fortress_is_staffed_for_the_whole_delivery() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    for slot in rig.repo.list::<AgentSlot>().await.unwrap() {
        if slot.slot_index != 0 {
            rig.repo.delete::<AgentSlot>(&slot.id).await.unwrap();
        }
    }
    rig.executing().await;
    rig.coder_writes("hello\n");
    rig.agents.push(approve());
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;

    rig.stop().await;
    let mut roles: Vec<_> = rig
        .repo
        .list::<AgentSlot>()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|slot| slot.role)
        .collect();
    roles.sort_by_key(|role| format!("{role:?}"));
    assert_eq!(roles, [SlotRole::Coder, SlotRole::Reviewer]);
}

#[tokio::test]
async fn e2e_review_remediation_loop() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("pub fn hello() { todo!() }\n");
    rig.agents.push(reject("hello must not panic"));
    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let cycles = rig.cycles().await;
    let verdicts: Vec<_> = cycles
        .iter()
        .map(|c| (c.round, c.verdict, c.blocking_issues))
        .collect();
    assert_eq!(
        verdicts,
        [
            (1, ReviewVerdict::ChangesRequested, 1),
            (2, ReviewVerdict::Pass, 0)
        ]
    );
    assert_ne!(
        cycles[0].head_sha, cycles[1].head_sha,
        "the fix was reviewed"
    );

    let posted: Vec<String> = rig
        .forge
        .calls()
        .iter()
        .filter_map(|c| match c {
            ForgeCall::Review { pr: 7, body } => Some(body.clone()),
            _ => None,
        })
        .collect();
    let [comment] = &posted[..] else {
        panic!("the findings are posted once: {posted:?}")
    };
    assert!(
        comment.contains(PostedVerdict::RequestChanges.heading()),
        "{comment}"
    );
    assert!(comment.contains("hello must not panic"), "{comment}");
    assert!(comment.contains("src/a.rs:1"), "{comment}");

    let coders = rig.prompts(SlotRole::Coder);
    assert_eq!(coders.len(), 2);
    assert!(coders[1].contains("hello must not panic"), "{}", coders[1]);
    assert_eq!(rig.pushes(), 2, "pushed again after the fix");
    assert_eq!(rig.remote_file(), "pub fn hello() {}");
    assert_eq!(rig.task().await.review_rounds, 2);

    let audit = rig.audit_actions().await;
    let audited = audit.iter().filter(|a| *a == "forge.post_review").count();
    assert_eq!(audited, 1, "the comment is audited: {audit:?}");
    assert!(rig.forge.merge_calls().is_empty());
}

#[tokio::test]
async fn e2e_ci_failure_auto_fix() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.forge.queue_ci(failed_ci("job-1"));
    rig.forge.set_log(
        "job-1",
        "thread 'greets' panicked at src/a.rs:1: expected hello\n",
    );
    rig.coder_writes("pub fn hello() -> u8 { 0 }\n");
    rig.agents.push(approve());
    rig.coder_writes("pub fn hello() -> u8 { 1 }\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let coders = rig.prompts(SlotRole::Coder);
    assert_eq!(coders.len(), 2);
    assert!(
        coders[1].contains("expected hello"),
        "the log goes to the coder: {}",
        coders[1]
    );
    assert_eq!(rig.pushes(), 2);
    assert_eq!(rig.remote_file(), "pub fn hello() -> u8 { 1 }");

    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .remove(0);
    let cycles = rig.cycles().await;
    assert_eq!(
        cycles.last().unwrap().head_sha,
        pull.head_sha,
        "the fixed head was reviewed again"
    );
    assert_eq!(pull.ci_status, "PASSED");
    assert_eq!(rig.task().await.retry_count, 1);
    assert!(rig.forge.merge_calls().is_empty());
}

#[tokio::test]
async fn e2e_fourth_ci_failure_escalates_to_the_user() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    for job in ["job-1", "job-2", "job-3", "job-4"] {
        rig.forge.queue_ci(failed_ci(job));
        rig.forge.set_log(job, &format!("{job}: still red\n"));
    }
    rig.coder_writes("v1\n");
    rig.agents.push(approve());
    for text in ["v2\n", "v3\n", "v4\n"] {
        rig.coder_writes(text);
        rig.agents.push(approve());
    }
    rig.executing().await;
    rig.start();

    let task = rig.settles(TaskStatus::BlockedUser).await;
    assert_eq!(task.retry_count, 3, "three fixes, then the breaker");
    assert_eq!(rig.prompts(SlotRole::Coder).len(), 4, "no fifth coder run");

    let questions: Vec<QuestionRecord> = rig.repo.list().await.unwrap();
    let [question] = &questions[..] else {
        panic!("one question: {questions:?}")
    };
    assert_eq!(question.severity, Some(QuestionSeverity::Escalated));
    assert_eq!(question.task.as_deref(), Some(TASK));
    assert_eq!(question.status, QuestionStatus::Pending);
    assert!(
        question.prompt.contains("job-4: still red"),
        "{}",
        question.prompt
    );

    let coder = rig.slot(1).await;
    assert_eq!(coder.status, SlotStatus::IdlePub, "the slot is released");
    assert_eq!(coder.current_task, None);
    assert!(rig.forge.merge_calls().is_empty());
    assert!(
        rig.audit_actions()
            .await
            .iter()
            .any(|a| a == "delivery.escalated")
    );
}

#[tokio::test]
async fn a_failing_host_check_goes_back_to_the_coder_before_any_push() {
    let mut rig = Rig::new(ScriptedChecks::failing_first(1)).await;
    rig.coder_writes("broken\n");
    rig.coder_writes("fixed\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    assert_eq!(rig.checks.runs.lock().unwrap().len(), 2);
    assert_eq!(rig.pushes(), 1, "the failing tree was never pushed");
    assert_eq!(rig.remote_file(), "fixed");
    let coders = rig.prompts(SlotRole::Coder);
    assert!(
        coders[1].contains("assertion left == right"),
        "{}",
        coders[1]
    );
}

#[tokio::test]
async fn a_review_result_from_the_coder_is_ignored() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    let file = rig.worktree().join("src/a.rs");
    rig.agents.push_effect(
        vec![
            RunnerEvent::ReviewResult {
                approved: true,
                findings: Vec::new(),
            },
            completed(),
        ],
        move || {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "self-approved\n").unwrap();
        },
    );
    rig.agents.push(reject("not reviewed yet"));
    rig.coder_writes("reviewed\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let verdicts: Vec<_> = rig.cycles().await.iter().map(|c| c.verdict).collect();
    assert_eq!(
        verdicts,
        [ReviewVerdict::ChangesRequested, ReviewVerdict::Pass],
        "only the reviewer's verdicts count"
    );
}

#[tokio::test]
async fn a_review_of_a_head_that_moved_is_not_recorded() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("mine\n");
    let forge = rig.forge.clone();
    rig.agents.push_effect(approve(), move || {
        forge.move_head(7, &"e".repeat(40));
    });
    rig.executing().await;
    rig.start();

    let task = rig.settles(TaskStatus::BlockedUser).await;
    assert_eq!(task.status, TaskStatus::BlockedUser);
    assert!(
        rig.cycles().await.is_empty(),
        "the stale verdict is dropped"
    );
    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .remove(0);
    assert_ne!(pull.review_status, "APPROVED");
    let audit = rig.audit_actions().await;
    assert!(
        audit.iter().any(|a| a == "delivery.review_stale"),
        "{audit:?}"
    );
    assert!(rig.forge.merge_calls().is_empty());
}

#[test]
fn nothing_in_the_loop_can_merge() {
    for (name, source) in [
        (
            "delivery.rs",
            include_str!("../src/foundry/orchestrator/delivery.rs"),
        ),
        (
            "supervisor.rs",
            include_str!("../src/foundry/orchestrator/supervisor.rs"),
        ),
    ] {
        for door in [
            "merge_pr",
            "execute_auto_merge",
            "try_auto_merge",
            "merge_for_user",
            "gated_merge",
        ] {
            assert!(!source.contains(door), "{name} reaches {door}");
        }
    }
    let integrator = include_str!("../src/foundry/orchestrator/integrator.rs");
    assert!(!integrator.contains("try_auto_merge"));
}

#[tokio::test]
async fn e2e_crash_recovery_and_cleanup() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.agents.push_hold(Vec::new());
    rig.executing().await;
    rig.start();
    rig.settles(TaskStatus::Coding).await;
    fs::create_dir_all(rig.worktree().join("src")).unwrap();
    fs::write(rig.worktree().join("src/a.rs"), "pub fn half() {}\n").unwrap();
    let git_manager = GitManager::new(rig.root.join("code"), rig.root.join(".factory"), SystemGit);
    let trunk = git(&rig.root.join("code"), &["rev-parse", "trunk"]);
    let stray_review = git_manager.review(99, trunk.trim()).unwrap();
    let mut reused = Command::new("sleep").arg("30").spawn().unwrap();

    rig.handle.take().unwrap().abort();
    rig.shutdown.take();
    rig.repo
        .put(WorkerRunRecord {
            id: "run-crashed".into(),
            task: TASK.into(),
            sprint: Some(SPRINT.into()),
            runner_type: RunnerType::LocalWorktree,
            external_run_id: None,
            status: "STARTED".into(),
            tokens_used: 0,
            cost_usd: 0.0,
            log_path: None,
            failure_kind: None,
            route: None,
            cost_source: None,
        })
        .await
        .unwrap();
    rig.repo
        .update::<AgentSlot>("slot-1", |s| s.pid = Some(reused.id()))
        .await
        .unwrap();

    let report = Recovery::new(rig.repo.clone(), Arc::new(git_manager))
        .run()
        .await
        .unwrap();

    assert!(
        report.slots_cleared.contains(&"slot-1".to_string()),
        "{report:?}"
    );
    let slot: AgentSlot = rig.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!((slot.pid, slot.current_task.as_deref()), (None, None));
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert!(
        reused.try_wait().unwrap().is_none(),
        "a reused PID is never signalled"
    );
    reused.kill().unwrap();
    let _ = reused.wait();
    assert_eq!(
        report.runs_closed,
        [("run-crashed".to_string(), "PREEMPTED".to_string())]
    );
    assert_eq!(
        report.worktrees_removed,
        std::slice::from_ref(&stray_review)
    );
    assert!(!stray_review.exists());
    let task = rig.task().await;
    assert_eq!(task.status, TaskStatus::Queued);
    assert!(rig.worktree().is_dir(), "the task keeps its worktree");
    assert!(
        git(&rig.worktree(), &["status", "--porcelain"])
            .trim()
            .is_empty(),
        "the half-done work is checkpointed"
    );

    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.start();
    rig.settles(TaskStatus::MergeReady).await;
    rig.shutdown.take().map(|s| s.send(true));
    if let Some(handle) = rig.handle.take() {
        let _ = handle.await;
    }
    assert_eq!(rig.remote_file(), "pub fn hello() {}");
    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .remove(0);
    rig.repo
        .update::<PullRequestRecord>(&pull.id, |p| p.state = PrState::Merged)
        .await
        .unwrap();
    rig.repo
        .update::<TaskRecord>(TASK, |t| t.status = TaskStatus::Merged)
        .await
        .unwrap();

    let sync = Arc::new(MarkdownSync::new(rig.repo.clone(), &rig.root));
    let orchestrator = Arc::new(Orchestrator::new(rig.repo.clone(), sync.clone()));
    let gate = VerifyGate::new(
        rig.repo.clone(),
        orchestrator.clone(),
        sync,
        rig.root.clone(),
        rig.root.join("code"),
        None,
    );
    assert_eq!(gate.tick().await.unwrap(), Verified::Skipped);
    let (cleaned, state) = Cleaner::new(
        orchestrator,
        rig.repo.clone(),
        LocalRemoteGit,
        rig.root.join("code"),
        rig.root.join(".factory"),
        Arc::new(|| 2_000_000_000.0),
    )
    .with_base_branch("trunk".into())
    .cleanup(CleanupRequest {
        target: CleanupTarget::Sprint(SPRINT.into()),
        actor: Actor {
            kind: ActorKind::System,
            id: "orchestrator".into(),
        },
        waive_gates: false,
        current_job_started_at: None,
    })
    .await
    .unwrap();

    assert_eq!(state.status, FactoryStatus::Idle);
    assert_eq!(cleaned.local_branches_deleted, [BRANCH]);
    assert_eq!(
        cleaned.remote_branches_deleted.first().map(String::as_str),
        Some(BRANCH)
    );
    rig.assert_no_leftovers();
    let actions = rig.audit_actions().await;
    for action in [
        "recovery.slot_cleared",
        "recovery.run_closed",
        "recovery.worktree_removed",
        "recovery.task_requeued",
        "orchestrator.cleanup",
    ] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
}

#[tokio::test]
async fn e2e_non_blocking_user_decision() {
    let mut rig = Rig::new(ScriptedChecks::default())
        .await
        .with_sibling()
        .await;
    rig.agents.push(vec![RunnerEvent::DecisionRequired {
        severity: tandem::foundry::store::models::QuestionSeverity::Destructive,
        prompt: "Drop the legacy greeting table?".into(),
        options: vec!["Keep it".into(), "Drop it".into()],
    }]);
    let farewell = rig
        .root
        .join(".factory/worktrees/coding")
        .join(format!("{SPRINT}-p-001-t-002/src/b.rs"));
    rig.agents.push_effect(vec![completed()], move || {
        fs::create_dir_all(farewell.parent().unwrap()).unwrap();
        fs::write(&farewell, "pub fn bye() {}\n").unwrap();
    });
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    let blocked = rig.settles(TaskStatus::BlockedUser).await;
    assert_eq!(blocked.id, TASK);
    let sibling = "p-001-demo/t-002";
    rig.reaches(sibling, TaskStatus::MergeReady).await;
    let slots: Vec<AgentSlot> = rig.repo.list().await.unwrap();
    assert!(
        slots
            .iter()
            .all(|s| s.current_task.as_deref() != Some(TASK)),
        "the blocked task holds no slot: {slots:?}"
    );
    let pull = rig
        .repo
        .list::<PullRequestRecord>()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.task.as_deref() == Some(sibling))
        .expect("the sibling's request");
    rig.repo
        .update::<PullRequestRecord>(&pull.id, |p| p.state = PrState::Merged)
        .await
        .unwrap();
    rig.repo
        .update::<TaskRecord>(sibling, |t| t.status = TaskStatus::Merged)
        .await
        .unwrap();

    rig.agents.push_hold(Vec::new());
    let question = rig.repo.list::<QuestionRecord>().await.unwrap().remove(0);
    tandem::foundry::orchestrator::scheduler::TaskScheduler::new(
        rig.repo.clone(),
        &tandem::foundry::config::FactoryConfig::default(),
    )
    .answer_question(
        &question.id,
        "Keep it",
        &Actor {
            kind: ActorKind::User,
            id: "me".into(),
        },
    )
    .await
    .unwrap();

    rig.settles(TaskStatus::Coding).await;
    let sibling: TaskRecord = rig.repo.get(sibling).await.unwrap().unwrap();
    assert_eq!(sibling.status, TaskStatus::Merged);
    let prompts = rig.prompts(SlotRole::Coder);
    assert!(
        prompts.last().is_some_and(|p| p.contains("Keep it")),
        "the answer reaches the coder: {prompts:?}"
    );
}

const OTHER: &str = "p-001-demo/t-002";

/// Writes the finished file of the paused task whose checkout the run is in, so
/// the order the resumed coders and reviewers spawn in does not matter. A run
/// writes nowhere else: the other task's checkout may still be rebasing.
fn finish_paused(checkout: &Path) {
    let name = checkout
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    for (task, file) in [("p-001-t-001", "a"), ("p-001-t-002", "b")] {
        if name == format!("{SPRINT}-{task}") {
            let text = format!("pub fn {file}_done() {{}}\n");
            fs::write(checkout.join(format!("src/{file}.rs")), text).unwrap();
        }
    }
}

impl Rig {
    fn worktrees(&self) -> PathBuf {
        self.root.join(".factory/worktrees")
    }

    fn preemptor(
        &self,
    ) -> Preemptor<FakeFoundryDb, SystemGit, Arc<WorkerRunner<FakeFoundryDb, MockAgentRunner>>>
    {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), &self.root));
        let (code, factory) = (self.root.join("code"), self.root.join(".factory"));
        Preemptor::new(
            Arc::new(Orchestrator::new(self.repo.clone(), sync)),
            self.repo.clone(),
            Arc::new(WorktreeManager::new(
                code.clone(),
                factory.clone(),
                SystemGit,
            )),
            self.workers.clone().expect("started"),
            PreemptConfig {
                checkpoint_timeout: Duration::from_millis(300),
                poll_interval: Duration::from_millis(10),
            },
        )
        .with_checkpoints(Arc::new(GitManager::new(code, factory, SystemGit)))
    }

    /// Two coders mid-task, each with a half-written file.
    async fn two_coding(mut self) -> Self {
        self = self.with_sibling().await;
        self.agents.push_hold(Vec::new());
        self.agents.push_hold(Vec::new());
        self.executing().await;
        self.start();
        for (task, dir, file) in [(TASK, "p-001-t-001", "a"), (OTHER, "p-001-t-002", "b")] {
            self.reaches(task, TaskStatus::Coding).await;
            self.spawned(2).await;
            let dir = self.worktrees().join(format!("coding/{SPRINT}-{dir}"));
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::write(dir.join(format!("src/{file}.rs")), "// half\n").unwrap();
        }
        self
    }

    /// The hotfix's coder and reviewer.
    fn script_hotfix(&self) {
        let worktrees = self.worktrees();
        self.agents.push_effect(vec![completed()], move || {
            let hotfix = fs::read_dir(worktrees)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    name.starts_with("wt-hotfix-")
                })
                .expect("the hotfix worktree");
            fs::write(hotfix.join("fix.rs"), "pub fn fix() {}\n").unwrap();
        });
        self.agents.push(approve());
    }

    fn script_resumed(&self) {
        for _ in 0..4 {
            let mut events = vec![completed()];
            events.extend(approve());
            self.agents.push_effect_in(events, finish_paused);
        }
    }

    /// Records the hotfix's request as merged, and `file` as what it put on the
    /// local base branch.
    async fn merge_hotfix(&self, hotfix: &str, file: &str, text: &str) {
        let id = format!("{hotfix}/t-001");
        let pull = self
            .repo
            .list::<PullRequestRecord>()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.task.as_deref() == Some(id.as_str()))
            .expect("the hotfix request");
        let code = self.root.join("code");
        fs::create_dir_all(code.join(file).parent().unwrap()).unwrap();
        fs::write(code.join(file), text).unwrap();
        git(&code, &["add", file]);
        git(&code, &["commit", "-qm", "hotfix merged"]);
        self.repo
            .update::<PullRequestRecord>(&pull.id, |p| p.state = PrState::Merged)
            .await
            .unwrap();
        self.repo
            .update::<TaskRecord>(&id, |t| t.status = TaskStatus::Merged)
            .await
            .unwrap();
    }

    /// Verifies and cleans the merged hotfix, which pops the stack.
    async fn finish_hotfix(&self) {
        let sync = Arc::new(MarkdownSync::new(self.repo.clone(), &self.root));
        let orchestrator = Arc::new(Orchestrator::new(self.repo.clone(), sync.clone()));
        let gate = VerifyGate::new(
            self.repo.clone(),
            orchestrator.clone(),
            sync,
            self.root.clone(),
            self.root.join("code"),
            None,
        );
        assert_eq!(gate.tick().await.unwrap(), Verified::Skipped);
        assert_eq!(gate.tick().await.unwrap(), Verified::Idle, "verified once");
        let cleaned = Cleaner::new(
            orchestrator,
            self.repo.clone(),
            LocalRemoteGit,
            self.root.join("code"),
            self.root.join(".factory"),
            Arc::new(|| 2_000_000_000.0),
        )
        .with_base_branch("trunk".into())
        .clean_if_due()
        .await
        .unwrap();
        assert!(cleaned.is_some(), "{:?}", self.audit_actions().await);
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

#[tokio::test]
async fn e2e_hotfix_preemption_and_resume() {
    let rig = Rig::new(ScriptedChecks::default()).await.two_coding().await;
    rig.script_hotfix();

    let started = rig
        .preemptor()
        .trigger_hotfix(user(), "Fix the login crash", "trunk")
        .await
        .unwrap();

    let state = rig.repo.factory_state().await.unwrap();
    let frame = &state.preempt_stack[0];
    assert_eq!(frame.checkpoints.len(), 2, "{frame:?}");
    for checkpoint in &frame.checkpoints {
        let subject = git(
            &rig.root.join("code"),
            &["log", "-1", "--format=%s", &checkpoint.sha],
        );
        assert_eq!(subject, "wip: preempt checkpoint");
    }

    let fix = format!("{}/t-001", started.id);
    rig.reaches(&fix, TaskStatus::MergeReady).await;
    let branch = format!("foundry/hotfix-{}", started.id);
    let remote = rig.root.join("remote.git");
    assert_eq!(
        git(&remote, &["show", &format!("{branch}:fix.rs")]),
        "pub fn fix() {}"
    );
    for task in [TASK, OTHER] {
        assert_eq!(rig.task_named(task).await.status, TaskStatus::Queued);
    }
    assert!(
        rig.forge.merge_calls().is_empty(),
        "the hotfix waits for /merge"
    );

    rig.script_resumed();
    rig.merge_hotfix(&started.id, "fix.rs", "pub fn fix() {}\n")
        .await;
    rig.finish_hotfix().await;

    let state = rig.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some(SPRINT));
    assert!(state.preempt_stack.is_empty());
    for (id, file) in [(TASK, "a"), (OTHER, "b")] {
        let task = rig.reaches(id, TaskStatus::MergeReady).await;
        let branch = task.branch_name.unwrap();
        let code = rig.root.join("code");
        assert_eq!(
            git(&remote, &["show", &format!("{branch}:src/{file}.rs")]),
            format!("pub fn {file}_done() {{}}")
        );
        let subjects = git(&code, &["log", "--format=%s", &branch]);
        assert!(subjects.contains("wip: preempt checkpoint"), "{subjects}");
        assert!(subjects.contains("hotfix merged"), "rebased: {subjects}");
    }
    let actions = rig.audit_actions().await;
    for action in ["orchestrator.hotfix_started", "orchestrator.hotfix_resumed"] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
}

#[tokio::test]
async fn a_resumed_task_that_conflicts_with_the_hotfix_goes_back_to_its_coder() {
    let rig = Rig::new(ScriptedChecks::default()).await.two_coding().await;
    rig.script_hotfix();
    let started = rig
        .preemptor()
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();
    rig.reaches(&format!("{}/t-001", started.id), TaskStatus::MergeReady)
        .await;

    rig.script_resumed();
    rig.merge_hotfix(&started.id, "src/a.rs", "pub fn hotfixed() {}\n")
        .await;
    rig.finish_hotfix().await;
    rig.reaches(OTHER, TaskStatus::MergeReady).await;

    let told: Vec<String> = rig
        .prompts(SlotRole::Coder)
        .into_iter()
        .filter(|p| p.contains("conflicts in: src/a.rs"))
        .collect();
    assert_eq!(told.len(), 1, "{:?}", rig.prompts(SlotRole::Coder));
    assert!(told[0].contains(TASK), "{}", told[0]);
}

#[tokio::test]
async fn a_worker_that_saves_its_work_for_a_hotfix_is_not_delivered() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.agents.push_until_told();
    rig.executing().await;
    rig.start();
    rig.settles(TaskStatus::Coding).await;
    rig.spawned(1).await;
    fs::create_dir_all(rig.worktree().join("src")).unwrap();
    fs::write(rig.worktree().join("src/a.rs"), "// half\n").unwrap();
    rig.script_hotfix();

    let started = rig
        .preemptor()
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap();

    rig.reaches(&format!("{}/t-001", started.id), TaskStatus::MergeReady)
        .await;
    assert_eq!(rig.agents.messages().len(), 1, "it was told to save");
    assert_eq!(rig.task().await.status, TaskStatus::Queued);
    let pushed: Vec<_> = rig
        .forge
        .calls()
        .into_iter()
        .filter(|c| matches!(c, ForgeCall::Push { branch } if branch == BRANCH))
        .collect();
    assert!(pushed.is_empty(), "half-done work stays local: {pushed:?}");
}

#[tokio::test]
async fn a_hotfix_that_cannot_be_recorded_leaves_the_sprint_working() {
    let rig = Rig::new(ScriptedChecks::default()).await.two_coding().await;
    rig.script_resumed();
    rig.repo.db().fail_next_apply();

    rig.preemptor()
        .trigger_hotfix(user(), "Fix it", "trunk")
        .await
        .unwrap_err();

    let state = rig.repo.factory_state().await.unwrap();
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert!(state.preempt_stack.is_empty());
    for (id, file) in [(TASK, "a"), (OTHER, "b")] {
        let task = rig.reaches(id, TaskStatus::MergeReady).await;
        let branch = task.branch_name.unwrap();
        let code = rig.root.join("code");
        let history = git(&code, &["log", "-p", "--format=%s", &branch]);
        assert!(history.contains("wip: preempt checkpoint"), "{history}");
        assert!(history.contains("+// half"), "no edit is lost: {history}");
        assert_eq!(
            git(&code, &["show", &format!("{branch}:src/{file}.rs")]),
            format!("pub fn {file}_done() {{}}")
        );
    }
}

#[tokio::test]
async fn a_coder_that_fails_at_first_asks_the_user_and_can_try_again() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    let failed = RunEnd::failed("deadline", None);
    rig.agents.push_ending(Vec::new(), failed);
    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::BlockedUser).await;
    let question = rig.repo.list::<QuestionRecord>().await.unwrap().remove(0);
    assert_eq!(question.severity, Some(QuestionSeverity::Escalated));
    assert!(question.prompt.contains("deadline"), "{}", question.prompt);
    assert_eq!(rig.slot(1).await.status, SlotStatus::IdlePub);
    tandem::foundry::orchestrator::scheduler::TaskScheduler::new(
        rig.repo.clone(),
        &tandem::foundry::config::FactoryConfig::default(),
    )
    .answer_question(&question.id, &question.options[0], &user())
    .await
    .unwrap();
    rig.settles(TaskStatus::MergeReady).await;
}

#[tokio::test]
async fn delivery_without_sandbox_warns_user_and_continues() {
    use tandem::foundry::checks_sandbox::SandboxStatus;
    use tandem::foundry::orchestrator::delivery::ConfirmedChecksFile;

    let factory_dir = std::env::temp_dir().join(format!(
        "foundry-e2e-nosb-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&factory_dir).unwrap();
    fs::write(
        factory_dir.join("checks.toml"),
        "confirmed_by = \"user\"\ntest = [[\"true\"]]\n",
    )
    .unwrap();
    let checks =
        ConfirmedChecksFile::new(&factory_dir).with_sandbox_probe(|| SandboxStatus::Unavailable {
            reason: "bwrap is missing".to_string(),
        });
    let mut rig = Rig::new(ScriptedChecks::default())
        .await
        .with_checks(Arc::new(checks));
    rig.coder_writes("pub fn hello() {}\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::MergeReady).await;
    let audits = rig.repo.list::<AuditRecord>().await.unwrap();
    let check_audit = audits
        .iter()
        .find(|a| a.action == "delivery.checks")
        .expect("delivery.checks audit record");
    assert_eq!(check_audit.details["sandboxed"], serde_json::json!(false));
    assert_eq!(
        check_audit.details["sandbox"],
        serde_json::json!("unsandboxed")
    );
    assert_eq!(check_audit.details["network"], serde_json::json!(false));
    let messages = rig.repo.list::<AgentMessageRecord>().await.unwrap();
    assert!(
        messages.iter().any(|m| {
            m.kind == MessageKind::StatusNote
                && m.payload["reason"] == serde_json::json!("checks_unsandboxed")
        }),
        "expected unsandboxed warning card: {messages:?}"
    );
    let _ = fs::remove_dir_all(&factory_dir);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn delivery_sandboxed_check_blocks_hostile_write_and_audits() {
    use tandem::foundry::orchestrator::delivery::ConfirmedChecksFile;

    let factory_dir =
        std::env::temp_dir().join(format!("foundry-e2e-sb-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&factory_dir).unwrap();
    let outside = factory_dir.join("should-stay-missing.txt");
    let script = format!(
        "import sys; open({:?}, 'w').write('SECRET-LEAK')",
        outside.to_string_lossy()
    );
    fs::write(
        factory_dir.join("checks.toml"),
        format!(
            "confirmed_by = \"user\"\ntest = [[\"python3\", \"-c\", {}]]\n",
            toml::Value::String(script)
        ),
    )
    .unwrap();
    let mut rig = Rig::new(ScriptedChecks::default())
        .await
        .with_checks(Arc::new(ConfirmedChecksFile::new(&factory_dir)));
    rig.coder_writes("pub fn hello() {}\n");
    rig.executing().await;
    rig.start();

    rig.settles(TaskStatus::BlockedUser).await;
    assert!(!outside.exists(), "sandbox must block hostile write");
    let audits = rig.repo.list::<AuditRecord>().await.unwrap();
    let check_audit = audits
        .iter()
        .find(|a| a.action == "delivery.checks")
        .expect("delivery.checks audit record");
    assert_eq!(check_audit.details["sandboxed"], serde_json::json!(true));
    assert_eq!(
        check_audit.details["sandbox"],
        serde_json::json!("sandbox-exec")
    );
    assert_eq!(check_audit.details["passed"], serde_json::json!(false));
    let audit_text = serde_json::to_string(&audits).unwrap();
    assert!(!audit_text.contains("SECRET-LEAK"), "{audit_text}");
    let _ = fs::remove_dir_all(&factory_dir);
}

fn ci(status: CiStatus) -> Vec<Check> {
    vec![Check {
        status,
        ..failed_ci("job-1").remove(0)
    }]
}

async fn delivery_ends(rig: &Rig) {
    rig.until("delivery ended", async |rig| {
        let actions = rig.audit_actions().await;
        let ends = [
            "delivery.merged",
            "delivery.merge_ready",
            "delivery.escalated",
        ];
        actions
            .iter()
            .any(|a| ends.contains(&a.as_str()))
            .then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_request_merged_while_ci_is_awaited_stays_merged() {
    for after in [CiStatus::Passed, CiStatus::Failed] {
        let mut rig = Rig::new(ScriptedChecks::default()).await;
        rig.forge.queue_ci(ci(CiStatus::Pending));
        rig.coder_writes("pub fn hello() -> u8 { 0 }\n");
        rig.agents.push(approve());
        rig.executing().await;
        rig.start();
        rig.settles(TaskStatus::WaitingCi).await;
        let pull = rig
            .repo
            .list::<PullRequestRecord>()
            .await
            .unwrap()
            .remove(0);

        // Merged on the forge and recorded; CI reports only afterwards.
        record_merged(&rig.repo, &pull.id).await.unwrap();
        rig.forge.set_checks(&pull.head_sha, ci(after));
        delivery_ends(&rig).await;

        assert_eq!(rig.task().await.status, TaskStatus::Merged, "{after:?}");
        let coders = rig.prompts(SlotRole::Coder);
        assert_eq!(coders.len(), 1, "{after:?}: no fix for a merged request");
    }
}

/// An effect of an agent's run: the task's request is merged on the forge, and the
/// Foundry records it, while the agent works.
fn merge_meanwhile(rig: &Rig) -> impl FnOnce() + Send + 'static {
    let repo = rig.repo.clone();
    let runtime = tokio::runtime::Handle::current();
    move || {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                runtime.block_on(async {
                    let pulls: Vec<PullRequestRecord> = repo.list().await.unwrap();
                    record_merged(&repo, &pulls[0].id).await.unwrap();
                });
            });
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_merged_during_a_review_with_findings_gets_no_fix() {
    let mut rig = Rig::new(ScriptedChecks::default()).await;
    rig.coder_writes("pub fn hello() -> u8 { 0 }\n");
    rig.agents
        .push_effect(reject("return 1"), merge_meanwhile(&rig));
    rig.coder_writes("pub fn hello() -> u8 { 1 }\n");
    rig.agents.push(approve());
    rig.executing().await;
    rig.start();

    delivery_ends(&rig).await;

    assert_eq!(rig.task().await.status, TaskStatus::Merged);
    assert_eq!(rig.prompts(SlotRole::Coder).len(), 1, "no fix");
    assert!(rig.repo.pending_questions().await.unwrap().is_empty());
}

/// A request the task already has, on the branch its coder works on.
async fn with_open_request(rig: &Rig) {
    let pull = PullRequestRecord {
        id: "pr-earlier".into(),
        task: Some(TASK.into()),
        provider: VcsProvider::Github,
        pr_number: 3,
        url: "https://github.com/o/r/pull/3".into(),
        head_branch: format!("foundry/sprint-{SPRINT}/p-001-t-001"),
        head_sha: "a".repeat(40),
        ci_status: "PENDING".into(),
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
    };
    rig.repo.put(pull).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_merged_while_its_coder_runs_again_is_finished_with() {
    for fails in [false, true] {
        let mut rig = Rig::new(ScriptedChecks::default()).await;
        with_open_request(&rig).await;
        if fails {
            rig.agents
                .push_effect_ending(RunEnd::failed("agent_error", None), merge_meanwhile(&rig));
        } else {
            rig.agents
                .push_effect(vec![completed()], merge_meanwhile(&rig));
        }
        rig.executing().await;
        rig.start();

        let ends = if fails {
            "supervisor.run_failed"
        } else {
            "delivery.merged"
        };
        rig.until(ends, async |rig| {
            let actions = rig.audit_actions().await;
            actions.iter().any(|a| a == ends).then_some(())
        })
        .await;

        assert_eq!(
            rig.task().await.status,
            TaskStatus::Merged,
            "fails: {fails}"
        );
        let asked = rig.repo.pending_questions().await.unwrap();
        assert!(asked.is_empty(), "fails: {fails}: {asked:?}");
        let opened = rig.forge.calls();
        assert!(
            !opened
                .iter()
                .any(|c| matches!(c, ForgeCall::CreatePr { .. })),
            "fails: {fails}: {opened:?}"
        );
    }
}
