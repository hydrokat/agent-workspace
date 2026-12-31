//! Opt-in auto-merge: what it merges, what it leaves to the user, and that nothing
//! happens without the setting and its confirmation.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TempDir;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::forge::mock::MockForge;
use tandem::foundry::forge::{Check, ForgeError, MergeState, Mergeable, ReviewDecision};
use tandem::foundry::orchestrator::merge::MergeProbe;
use tandem::foundry::orchestrator::pr_status::{PrStatus, StatusPoller};
use tandem::foundry::runner::settings::Confirmation;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::{Repo, sha256_hex};
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::tui::actions::{Action, Executor, Reply};
use tandem::prs::gated_merge::{
    MergeError, MergeGateEvidence, MergeTarget, StagingGate, execute_permitted_merge,
};
use tandem::prs::remote::Remote;
use tandem::prs::runner::RunError;
use tandem::prs::{CiStatus, CliRun, CliRunner};

const HEAD: &str = "3f2a91c0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TASK: &str = "task-1";

fn check(status: CiStatus) -> Check {
    Check {
        id: format!("job-{status:?}"),
        run_id: "run-1".into(),
        name: "build".into(),
        workflow: "ci".into(),
        status,
        conclusion: None,
        failure: None,
        started_at: None,
        completed_at: None,
        url: String::new(),
    }
}

fn state(head: &str) -> MergeState {
    MergeState {
        head_sha: head.into(),
        open: true,
        draft: false,
        mergeable: Mergeable::Yes,
        review: ReviewDecision::None,
        blocked: false,
    }
}

fn ready_task(id: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        spec: Some("p-001-demo".into()),
        sprint: Some("s-001-demo".into()),
        code: "t-001".into(),
        title: "Rate limit guard".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status: TaskStatus::MergeReady,
        objectives_done: 0,
        objectives_total: 1,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: None,
        retry_count: 0,
        review_rounds: 1,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

/// What the forge's CLI does with a merge.
#[derive(Clone, Copy, PartialEq)]
enum Merging {
    Works,
    Refused,
    LookupFails,
    /// Works, but takes long enough for a second merge to start.
    Slow,
}

struct Desk {
    _tmp: TempDir,
    root: std::path::PathBuf,
    repo: Repo<FakeFoundryDb>,
    executor: Executor<FakeFoundryDb>,
    forge: Arc<MockForge>,
    merges: Arc<Mutex<Vec<Vec<String>>>>,
    merging: Arc<Mutex<Merging>>,
    /// The commit the CLI reports just before a merge.
    live: Arc<Mutex<&'static str>>,
    id: String,
}

/// A workspace whose one request passed its review and its CI.
async fn desk_with(env: &'static [(&'static str, &'static str)]) -> Desk {
    let tmp = TempDir::new();
    let root = tmp.path().canonicalize().unwrap();
    tandem::foundry::store::bootstrap::ensure_factory_layout(&root).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "https://github.com/o/r.git"],
    ] {
        let git = Command::new("git").arg("-C").arg(&root).args(args).status();
        assert!(git.unwrap().success());
    }
    let hash = &sha256_hex(root.to_string_lossy().as_bytes())[..8];
    let ticks = Arc::new(AtomicU64::new(1_000_000));
    let repo = Repo::new(Arc::new(FakeFoundryDb::new())).with_clock(Arc::new(move || {
        ticks.fetch_add(1, Ordering::SeqCst) as f64
    }));
    let forge = Arc::new(MockForge::new());
    let merges: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let merging = Arc::new(Mutex::new(Merging::Works));
    let live = Arc::new(Mutex::new(HEAD));
    let runner: CliRunner = {
        let (merges, merging, live) = (merges.clone(), merging.clone(), live.clone());
        Arc::new(move |_: &Path, args: &[String]| {
            let mode = *merging.lock().unwrap();
            let view = args.get(1).map(String::as_str) == Some("view");
            if view && mode == Merging::LookupFails {
                return Err(RunError::Timeout);
            }
            if !view {
                merges.lock().unwrap().push(args.to_vec());
            }
            if mode == Merging::Slow {
                std::thread::sleep(Duration::from_millis(300));
            }
            let head = *live.lock().unwrap();
            Ok(CliRun {
                code: i32::from(!view && mode == Merging::Refused),
                stdout: format!(r#"{{"headRefOid":"{head}","state":"OPEN","isDraft":false}}"#),
                stderr: String::new(),
            })
        })
    };
    let probe: Arc<dyn MergeProbe> = forge.clone();
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let executor = Executor::new(repo.clone(), sync, root.clone())
        .with_env(Arc::new(move |name| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }))
        .with_pane_role(Arc::new(|_| None))
        .with_merge_runner(Arc::new(move |_| runner.clone()))
        .with_probes(Arc::new(move |_, _| Some(probe.clone())));
    let desk = Desk {
        id: format!("pr-github-42-{hash}"),
        _tmp: tmp,
        root,
        repo,
        executor,
        forge,
        merges,
        merging,
        live,
    };
    desk.add(&desk.id, 42, TASK).await;
    desk.repo.put(running(false)).await.unwrap();
    desk
}

/// The sprint of `ready_task`, being built.
fn running(paused: bool) -> FactoryState {
    FactoryState {
        status: FactoryStatus::ExecutingSprint,
        current_sprint: Some("s-001-demo".into()),
        paused,
        ..FactoryState::default()
    }
}

async fn desk() -> Desk {
    let desk = desk_with(&[]).await;
    desk.turn_on().await;
    desk
}

impl Desk {
    async fn add(&self, id: &str, number: u64, task: &str) {
        self.repo
            .put(PullRequestRecord {
                id: id.into(),
                task: Some(task.into()),
                provider: VcsProvider::Github,
                pr_number: number,
                url: format!("https://github.com/o/r/pull/{number}"),
                head_branch: format!("foundry/{task}"),
                head_sha: HEAD.into(),
                ci_status: "PASSED".into(),
                review_status: "PASS".into(),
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
            })
            .await
            .unwrap();
        self.repo.put(ready_task(task)).await.unwrap();
        self.review(id, HEAD, ReviewVerdict::Pass, 0).await;
        self.forge.set_merge_state(number, state(HEAD));
        self.forge.set_checks(HEAD, vec![check(CiStatus::Passed)]);
    }

    async fn review(&self, pull: &str, head: &str, verdict: ReviewVerdict, issues: u32) {
        self.repo
            .put(ReviewCycleRecord {
                id: format!("review-{pull}-{head}-{verdict:?}"),
                task: TASK.into(),
                pull_request: pull.into(),
                head_sha: head.into(),
                round: 1,
                verdict,
                blocking_issues: issues,
                summary: None,
                reviewer_slot: Some(2),
                at: self.repo.now(),
            })
            .await
            .unwrap();
    }

    async fn set(&self, value: &str) {
        let action = Action::SetSetting {
            key: "auto_merge".into(),
            value: value.into(),
        };
        let reply = self.executor.execute(action).await.remove(0);
        assert!(matches!(reply, Reply::Settings { .. }), "{reply:?}");
    }

    async fn turn_on(&self) {
        self.set("on").await;
        let confirm = Action::Confirm(Confirmation::AutoMerge);
        self.executor.execute(confirm).await;
    }

    async fn look(&self) -> BTreeMap<String, PrStatus> {
        StatusPoller::new(self.repo.clone())
            .poll(&|pull| self.executor.probe_for(pull))
            .await
    }

    /// One poll of the forge, as the dashboard does it.
    async fn poll(&self) {
        let seen = self.look().await;
        self.executor.auto_merge(&seen).await.unwrap();
    }

    fn merges(&self) -> usize {
        self.merges.lock().unwrap().len()
    }

    async fn cards(&self) -> Vec<String> {
        let mut cards: Vec<AgentMessageRecord> = self.repo.list().await.unwrap();
        cards.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
        cards
            .iter()
            .filter_map(|c| Some(c.payload.get("text")?.as_str()?.to_string()))
            .collect()
    }

    async fn audits(&self, action: &str) -> Vec<AuditRecord> {
        let mut all: Vec<AuditRecord> = self.repo.list().await.unwrap();
        all.retain(|a| a.action == action);
        all
    }

    async fn task(&self) -> TaskStatus {
        self.repo
            .get::<TaskRecord>(TASK)
            .await
            .unwrap()
            .unwrap()
            .status
    }

    /// Moves every attempt far enough back that it can no longer be running.
    async fn age_attempts(&self) {
        for attempt in self.audits("merge.auto_executed").await {
            let older = |a: &mut AuditRecord| a.at -= 1000.0;
            self.repo.update(&attempt.id, older).await.unwrap();
        }
    }

    /// One poll, and why it left what had passed.
    async fn held(&self) -> Vec<String> {
        let seen = self.look().await;
        self.executor.auto_merge(&seen).await.unwrap()
    }

    /// Two polls: nothing is merged, and one card gives `why` (or there is none).
    async fn waits(&self, why: Option<&str>) {
        self.poll().await;
        self.poll().await;
        assert_eq!(self.merges(), 0, "{why:?}");
        let cards = self.cards().await;
        match why {
            None => assert!(cards.is_empty(), "{cards:?}"),
            Some(why) => {
                assert_eq!(cards.len(), 1, "{cards:?}");
                assert!(cards[0].contains(why), "{cards:?}");
                assert!(cards[0].contains("PR #42 needs you"), "{cards:?}");
                assert!(cards[0].contains("/merge #42"), "{cards:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_request_that_passed_everything_is_merged_at_the_checked_commit() {
    let desk = desk().await;
    desk.poll().await;
    desk.poll().await;

    let merges = desk.merges.lock().unwrap().clone();
    assert_eq!(merges.len(), 1);
    assert!(
        merges[0]
            .windows(2)
            .any(|w| w == ["--match-head-commit", HEAD])
    );
    assert_eq!(desk.task().await, TaskStatus::Merged);
    let cards = desk.cards().await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(
        cards[0].starts_with("Merged automatically: t-001"),
        "{cards:?}"
    );
    assert!(cards[0].contains("PR #42, 3f2a91c"), "{cards:?}");

    let executed = desk.audits("merge.auto_executed").await.remove(0);
    assert_eq!(executed.actor.kind, ActorKind::System);
    assert_eq!(executed.details["head_sha"], HEAD);
    assert_eq!(executed.details["confirmed_by"]["kind"], "user");
    assert!(executed.details["confirmed_at"].as_f64().unwrap() > 0.0);
    assert!(executed.at < desk.audits("merge.completed").await[0].at);
}

#[tokio::test]
async fn nothing_is_merged_without_the_setting_and_its_confirmation() {
    let off = desk_with(&[]).await;
    off.waits(None).await;

    let unconfirmed = desk_with(&[]).await;
    unconfirmed.set("on").await;
    unconfirmed.waits(None).await;

    let withdrawn = desk().await;
    withdrawn.set("off").await;
    let config = withdrawn.root.join(".factory/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace("auto_merge = false", "auto_merge = true"),
    )
    .unwrap();
    let loaded = FactoryConfig::load(&withdrawn.root.join(".factory"), &Default::default());
    assert!(loaded.unwrap().auto_merge, "an edit of the file alone");
    withdrawn.waits(None).await;
}

#[tokio::test]
async fn turning_it_off_stops_a_merge_already_judged_ready() {
    let desk = desk().await;
    let seen = desk.look().await;
    desk.set("off").await;
    desk.executor.auto_merge(&seen).await.unwrap();
    assert_eq!(desk.merges(), 0);
}

#[tokio::test]
async fn each_gate_that_needs_the_user_leaves_one_card() {
    let ci = async |checks: Vec<Check>, why: Option<&str>| {
        let desk = desk().await;
        desk.forge.set_checks(HEAD, checks);
        desk.waits(why).await;
    };
    ci(vec![check(CiStatus::Failed)], Some("CI failed")).await;
    ci(vec![check(CiStatus::Canceled)], Some("CI was canceled")).await;
    ci(vec![check(CiStatus::Manual)], Some("manual step")).await;
    ci(Vec::new(), Some("no CI checks")).await;
    ci(vec![check(CiStatus::Running)], None).await;
    ci(vec![check(CiStatus::Pending)], None).await;

    let forge = async |change: fn(&mut MergeState), why: Option<&str>| {
        let desk = desk().await;
        let mut changed = state(HEAD);
        change(&mut changed);
        desk.forge.set_merge_state(42, changed);
        desk.waits(why).await;
    };
    forge(|s| s.mergeable = Mergeable::Conflicts, Some("conflicts")).await;
    forge(|s| s.draft = true, Some("draft")).await;
    forge(|s| s.review = ReviewDecision::Required, Some("approval")).await;
    forge(
        |s| s.review = ReviewDecision::ChangesRequested,
        Some("approval"),
    )
    .await;
    forge(|s| s.blocked = true, Some("Branch protection")).await;
    forge(|s| s.mergeable = Mergeable::Unknown, None).await;
    forge(|s| s.open = false, None).await;

    let changes = desk().await;
    let id = changes.id.clone();
    changes
        .review(&id, HEAD, ReviewVerdict::ChangesRequested, 2)
        .await;
    changes.waits(Some("asked for changes")).await;

    let staging = desk().await;
    let failed = |p: &mut PullRequestRecord| p.staging_status = "FAILED".into();
    staging.repo.update(&staging.id, failed).await.unwrap();
    staging.waits(Some("Staging failed")).await;

    let asked = desk().await;
    asked
        .repo
        .put(QuestionRecord {
            id: "question-1".into(),
            sprint: None,
            task: Some(TASK.into()),
            kind: QuestionKind::Decision,
            prompt: "Which one?".into(),
            options: Vec::new(),
            answer: None,
            kb_checked_paths: Vec::new(),
            kb_vagueness_reason: None,
            status: QuestionStatus::Pending,
            actor: Actor {
                kind: ActorKind::System,
                id: "delivery".into(),
            },
            severity: None,
            progress_pct: 0,
            resolved_at: None,
            repo_id: None,
            room_id: None,
            priority: None,
        })
        .await
        .unwrap();
    asked.waits(Some("question about it is open")).await;
}

#[tokio::test]
async fn a_request_the_foundry_never_reviewed_is_left_alone() {
    let desk = desk().await;
    let reviews: Vec<ReviewCycleRecord> = desk.repo.list().await.unwrap();
    for review in reviews {
        desk.repo
            .delete::<ReviewCycleRecord>(&review.id)
            .await
            .unwrap();
    }
    desk.waits(None).await;
}

#[tokio::test]
async fn a_task_that_is_not_ready_or_a_paused_sprint_is_not_merged() {
    let working = desk().await;
    let queued = |t: &mut TaskRecord| t.status = TaskStatus::WaitingCi;
    working.repo.update(TASK, queued).await.unwrap();
    working.waits(None).await;

    let paused = desk().await;
    let state = running(true);
    paused.repo.put(state).await.unwrap();
    paused.waits(None).await;
}

#[tokio::test]
async fn a_commit_pushed_after_the_check_stops_the_merge() {
    let raced = desk().await;
    *raced.live.lock().unwrap() = NEXT;
    raced.poll().await;
    assert_eq!(raced.merges(), 0, "the CLI saw another commit");
    assert!(raced.audits("merge.auto_executed").await.is_empty());

    let seen = raced.look().await;
    raced.forge.set_merge_state(42, state(NEXT));
    raced.forge.set_checks(NEXT, vec![check(CiStatus::Passed)]);
    raced.executor.auto_merge(&seen).await.unwrap();
    assert_eq!(raced.merges(), 0, "the live check saw another commit");
    raced.waits(Some("older commit")).await;

    let id = raced.id.clone();
    raced.review(&id, NEXT, ReviewVerdict::Pass, 0).await;
    raced.poll().await;
    assert_eq!(raced.merges(), 1, "reviewed again, so it is merged");
}

#[tokio::test]
async fn a_refused_merge_is_tried_once_per_commit() {
    let desk = desk().await;
    *desk.merging.lock().unwrap() = Merging::Refused;
    for _ in 0..3 {
        desk.poll().await;
    }
    assert_eq!(desk.merges(), 1);
    assert_eq!(desk.task().await, TaskStatus::MergeReady);
    let cards = desk.cards().await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(
        cards[0].contains("did not confirm the automatic merge"),
        "{cards:?}"
    );
}

#[tokio::test]
async fn a_forge_that_does_not_answer_uses_up_no_try() {
    let desk = desk().await;
    *desk.merging.lock().unwrap() = Merging::LookupFails;
    desk.waits(None).await;
    *desk.merging.lock().unwrap() = Merging::Works;
    desk.poll().await;
    assert_eq!(desk.merges(), 1);
}

#[tokio::test]
async fn a_merge_cut_off_by_a_crash_is_recorded_once_and_not_repeated() {
    let desk = desk().await;
    desk.poll().await;
    let ready = |t: &mut TaskRecord| t.status = TaskStatus::MergeReady;
    let as_before = async |state: PrState| {
        for card in desk.repo.list::<AgentMessageRecord>().await.unwrap() {
            desk.repo
                .delete::<AgentMessageRecord>(&card.id)
                .await
                .unwrap();
        }
        desk.repo.update(TASK, ready).await.unwrap();
        let set = |p: &mut PullRequestRecord| p.state = state;
        desk.repo.update(&desk.id, set).await.unwrap();
    };

    as_before(PrState::Merged).await;
    desk.poll().await;
    desk.poll().await;
    assert_eq!(desk.merges(), 1);
    assert_eq!(desk.task().await, TaskStatus::Merged);
    assert_eq!(desk.cards().await.len(), 1);

    as_before(PrState::Open).await;
    desk.poll().await;
    assert!(desk.cards().await.is_empty(), "it may still be running");
    desk.age_attempts().await;
    desk.poll().await;
    desk.poll().await;
    assert_eq!(desk.merges(), 1, "this commit was tried before");
    let cards = desk.cards().await;
    assert!(
        cards.len() == 1 && cards[0].contains("did not confirm"),
        "{cards:?}"
    );
}

#[tokio::test]
async fn one_request_is_merged_per_poll() {
    let desk = desk().await;
    let second = desk.id.replace("-42-", "-43-");
    desk.add(&second, 43, "task-2").await;
    desk.poll().await;
    assert_eq!(desk.merges(), 1);
    desk.poll().await;
    assert_eq!(desk.merges(), 2);
}

#[tokio::test]
async fn a_dashboard_in_an_agents_terminal_merges_nothing() {
    let desk = desk_with(&[("TANDEM_ROLE", "worker")]).await;
    let config = desk.root.join(".factory");
    FactoryConfig::set(&config, "auto_merge", "on").unwrap();
    let refused = desk
        .executor
        .execute(Action::Confirm(Confirmation::AutoMerge))
        .await;
    assert!(matches!(refused[0], Reply::Failed(_)), "{refused:?}");
    desk.repo
        .put(AuditRecord {
            id: Confirmation::AutoMerge.id(),
            at: 1.0,
            actor: Actor {
                kind: ActorKind::User,
                id: "user".into(),
            },
            action: "settings.confirm_auto_merge".into(),
            subject: "on".into(),
            details: serde_json::json!({}),
        })
        .await
        .unwrap();
    desk.waits(None).await;
}

#[tokio::test]
async fn the_dashboard_loop_merges_and_stops_when_asked() {
    let desk = desk().await;
    let Desk {
        repo,
        executor,
        merges,
        ..
    } = desk;
    let (statuses, mut seen) = tokio::sync::mpsc::channel(1);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let following = tokio::spawn(tandem::foundry::tui::follow_requests(
        Arc::new(executor),
        repo,
        Duration::from_secs(3600),
        statuses,
        stopped,
    ));
    let first = tokio::time::timeout(Duration::from_secs(10), seen.recv()).await;
    assert!(matches!(first, Ok(Some(Reply::PrStatuses(_)))), "{first:?}");
    stop.send(true).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), following).await;
    assert!(ended.is_ok(), "it did not stop");
    assert_eq!(merges.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_merge_itself_refuses_without_the_users_own_confirmation() {
    let desk = desk_with(&[]).await;
    let evidence = MergeGateEvidence {
        provider: tandem::prs::VcsProvider::GitHub,
        pr_number: 42,
        head_sha: HEAD.into(),
        review_rounds: 1,
        open_review_issues: 0,
        ci_status: CiStatus::Passed,
        staging_status: StagingGate::Pending,
    };
    let remote = Remote {
        provider: tandem::prs::VcsProvider::GitHub,
        host: "github.com".into(),
    };
    let target = MergeTarget {
        repo: &desk.root,
        remote: &remote,
    };
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = calls.clone();
    let runner: CliRunner = Arc::new(move |_: &Path, args: &[String]| {
        seen.lock().unwrap().push(args[1].clone());
        Ok(CliRun {
            code: 0,
            stdout: format!(r#"{{"headRefOid":"{HEAD}","state":"OPEN","isDraft":false}}"#),
            stderr: String::new(),
        })
    });
    let run = async |evidence: &MergeGateEvidence| {
        execute_permitted_merge(&desk.repo, &target, evidence, "try-1", &runner).await
    };
    let confirmed_by = async |kind: ActorKind| {
        let record = AuditRecord {
            id: Confirmation::AutoMerge.id(),
            at: 1.0,
            actor: Actor {
                kind,
                id: "someone".into(),
            },
            action: "settings.confirm_auto_merge".into(),
            subject: "on".into(),
            details: serde_json::json!({}),
        };
        desk.repo.put(record).await.unwrap();
    };

    assert_eq!(run(&evidence).await, Err(MergeError::NotConfirmed));
    confirmed_by(ActorKind::Agent).await;
    assert_eq!(run(&evidence).await, Err(MergeError::NotConfirmed));
    confirmed_by(ActorKind::User).await;
    for broken in [
        MergeGateEvidence {
            ci_status: CiStatus::Running,
            ..evidence.clone()
        },
        MergeGateEvidence {
            open_review_issues: 1,
            ..evidence.clone()
        },
        MergeGateEvidence {
            staging_status: StagingGate::Failed,
            ..evidence.clone()
        },
    ] {
        let refused = run(&broken).await;
        assert!(
            matches!(refused, Err(MergeError::GatesNotMet(_))),
            "{refused:?}"
        );
    }
    assert!(!calls.lock().unwrap().contains(&"merge".to_string()));
    assert!(run(&evidence).await.is_ok());
    assert_eq!(run(&evidence).await, Err(MergeError::AlreadyTried));
    let merges = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| *c == "merge")
        .count();
    assert_eq!(merges, 1);
}

#[tokio::test]
async fn a_request_that_passed_but_waits_says_why() {
    let paused = desk().await;
    let state = running(true);
    paused.repo.put(state).await.unwrap();
    let held = paused.held().await;
    assert_eq!(
        held,
        ["PR #42 (3f2a91c) was not merged automatically: the Foundry is paused."]
    );
    assert_eq!(paused.merges(), 0);
    assert!(paused.cards().await.is_empty());

    let failed = desk().await;
    failed.forge.set_checks(HEAD, vec![check(CiStatus::Failed)]);
    let held = failed.held().await;
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("CI failed"), "{held:?}");

    let running = desk().await;
    running
        .forge
        .set_checks(HEAD, vec![check(CiStatus::Running)]);
    assert!(running.held().await.is_empty(), "it has not passed yet");
}

#[tokio::test]
async fn turned_on_without_confirmation_it_is_said_to_be_unconfirmed() {
    let desk = desk_with(&[]).await;
    assert!(!desk.executor.auto_merge_unconfirmed().await, "it is off");

    desk.set("on").await;
    assert!(desk.executor.auto_merge_unconfirmed().await);
    assert!(desk.held().await.is_empty());
    assert_eq!(desk.merges(), 0);

    desk.turn_on().await;
    assert!(!desk.executor.auto_merge_unconfirmed().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_screens_make_one_merge_call() {
    let desk = desk().await;
    *desk.merging.lock().unwrap() = Merging::Slow;
    let seen = desk.look().await;
    let Desk {
        repo,
        executor,
        merges,
        ..
    } = desk;
    let executor = Arc::new(executor);
    let screens: Vec<_> = (0..2)
        .map(|_| {
            let (executor, seen) = (executor.clone(), seen.clone());
            tokio::spawn(async move { executor.auto_merge(&seen).await })
        })
        .collect();
    for screen in screens {
        screen.await.unwrap().unwrap();
    }

    assert_eq!(merges.lock().unwrap().len(), 1);
    let task = repo.get::<TaskRecord>(TASK).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Merged);
    let cards: Vec<AgentMessageRecord> = repo.list().await.unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
}

type Loop = (
    tokio::sync::mpsc::Receiver<Reply>,
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
);

fn follow(executor: Executor<FakeFoundryDb>, repo: Repo<FakeFoundryDb>) -> Loop {
    let (statuses, seen) = tokio::sync::mpsc::channel(1);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let following = tokio::spawn(tandem::foundry::tui::follow_requests(
        Arc::new(executor),
        repo,
        Duration::from_millis(10),
        statuses,
        stopped,
    ));
    (seen, stop, following)
}

/// What the loop says about auto-merge in its next polls.
async fn said(
    seen: &mut tokio::sync::mpsc::Receiver<Reply>,
    polls: usize,
) -> Vec<(bool, Vec<String>)> {
    let mut said = Vec::new();
    let mut polled = 0;
    while polled < polls {
        let next = tokio::time::timeout(Duration::from_secs(10), seen.recv()).await;
        match next.expect("a reply").expect("the loop runs") {
            Reply::PrStatuses(_) => polled += 1,
            Reply::AutoMerge { unconfirmed, held } => said.push((unconfirmed, held)),
            other => panic!("{other:?}"),
        }
    }
    said
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_loop_says_each_reason_once() {
    let desk = desk().await;
    let state = running(true);
    desk.repo.put(state).await.unwrap();
    let (mut seen, stop, following) = follow(desk.executor, desk.repo);

    let said = said(&mut seen, 4).await;

    assert_eq!(said.len(), 1, "{said:?}");
    assert!(!said[0].0);
    assert!(said[0].1[0].contains("paused"), "{said:?}");
    drop(seen);
    let _ = stop.send(true);
    following.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_loop_merges_nothing_unconfirmed_and_says_so() {
    let desk = desk_with(&[]).await;
    desk.set("on").await;
    let merges = desk.merges.clone();
    let (mut seen, stop, following) = follow(desk.executor, desk.repo);

    let said = said(&mut seen, 3).await;

    assert_eq!(said, [(true, Vec::new())]);
    assert_eq!(merges.lock().unwrap().len(), 0);
    drop(seen);
    let _ = stop.send(true);
    following.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quitting_during_a_merge_finishes_and_records_it() {
    let desk = desk().await;
    *desk.merging.lock().unwrap() = Merging::Slow;
    let (merges, repo) = (desk.merges.clone(), desk.repo.clone());
    let (seen, stop, following) = follow(desk.executor, desk.repo);
    while merges.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    drop(seen);
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), following)
        .await
        .expect("it stops")
        .unwrap();

    let task = repo.get::<TaskRecord>(TASK).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Merged);
}

#[tokio::test]
async fn requests_of_a_sprint_that_is_not_running_are_left_to_the_user() {
    for current in [None, Some("s-002-other".to_string())] {
        let desk = desk().await;
        let state = FactoryState {
            current_sprint: current.clone(),
            ..running(false)
        };
        desk.repo.put(state).await.unwrap();

        let held = desk.held().await;

        assert_eq!(
            held,
            ["PR #42 (3f2a91c) was not merged automatically: its sprint is not running."],
            "{current:?}"
        );
        assert_eq!(desk.merges(), 0);
    }
}

#[tokio::test]
async fn a_question_an_agent_is_working_on_still_holds_the_merge() {
    let desk = desk().await;
    let working = question(QuestionStatus::Processing);
    desk.repo.put(working).await.unwrap();

    desk.waits(Some("question about it is open")).await;
}

#[tokio::test]
async fn a_cancelled_sprint_keeps_its_requests_for_the_user_also_when_it_runs_again() {
    let desk = desk().await;
    let cancelled = desk
        .executor
        .execute(Action::CancelSprint { confirmed: true })
        .await;
    assert!(matches!(&cancelled[..], [Reply::Said(_)]), "{cancelled:?}");

    // The sprint built again, then the task moved to another one that runs.
    for sprint in ["s-001-demo", "s-002-other"] {
        let mut task: TaskRecord = desk.repo.get(TASK).await.unwrap().unwrap();
        task.sprint = Some(sprint.into());
        desk.repo.put(task).await.unwrap();
        let state = FactoryState {
            current_sprint: Some(sprint.into()),
            ..running(false)
        };
        desk.repo.put(state).await.unwrap();

        let held = desk.held().await;

        assert_eq!(
            held,
            ["PR #42 (3f2a91c) was not merged automatically: its sprint was cancelled."],
            "{sprint}"
        );
        assert_eq!(desk.merges(), 0);
    }
}

fn question(status: QuestionStatus) -> QuestionRecord {
    QuestionRecord {
        id: "question-1".into(),
        sprint: None,
        task: Some(TASK.into()),
        kind: QuestionKind::Decision,
        prompt: "Which one?".into(),
        options: Vec::new(),
        answer: None,
        kb_checked_paths: Vec::new(),
        kb_vagueness_reason: None,
        status,
        actor: Actor {
            kind: ActorKind::System,
            id: "delivery".into(),
        },
        severity: None,
        progress_pct: 0,
        resolved_at: None,
        repo_id: None,
        room_id: None,
        priority: None,
    }
}

/// What arrives while a check runs.
#[derive(Debug, Clone, Copy)]
enum Arrives {
    Pause,
    Question,
}

/// A forge whose check, once `armed`, takes long enough for something to arrive.
struct Meanwhile {
    forge: Arc<MockForge>,
    repo: Repo<FakeFoundryDb>,
    runtime: tokio::runtime::Handle,
    armed: AtomicBool,
    arrives: Arrives,
}

impl MergeProbe for Meanwhile {
    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError> {
        if self.armed.load(Ordering::SeqCst) {
            let arrived = async {
                match self.arrives {
                    Arrives::Pause => self.repo.put(running(true)).await,
                    Arrives::Question => self.repo.put(question(QuestionStatus::Pending)).await,
                }
            };
            self.runtime.block_on(arrived).unwrap();
        }
        MergeProbe::merge_state(&*self.forge, pr)
    }

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError> {
        MergeProbe::list_checks(&*self.forge, head)
    }

    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError> {
        MergeProbe::rerun_failed_ci(&*self.forge, head)
    }

    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError> {
        MergeProbe::fetch_failed_ci_logs(&*self.forge, head)
    }
}

#[tokio::test]
async fn a_pause_or_a_question_during_the_last_check_stops_that_merge() {
    for arrives in [Arrives::Pause, Arrives::Question] {
        let mut desk = desk().await;
        let probe = Arc::new(Meanwhile {
            forge: desk.forge.clone(),
            repo: desk.repo.clone(),
            runtime: tokio::runtime::Handle::current(),
            armed: AtomicBool::new(false),
            arrives,
        });
        let seam: Arc<dyn MergeProbe> = probe.clone();
        desk.executor = desk
            .executor
            .with_probes(Arc::new(move |_, _| Some(seam.clone())));
        let seen = desk.look().await;
        probe.armed.store(true, Ordering::SeqCst);

        desk.executor.auto_merge(&seen).await.unwrap();

        assert_eq!(desk.merges(), 0, "{arrives:?}");
    }
}
