use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tandem::factory::broker::git::{AllowedGitSubcommand, GitError, run_git, run_git_with_config};
use tandem::foundry::git::HARDENED_CONFIG;
use tandem::foundry::git::refs::is_foundry_branch;
use tandem::foundry::git::worktrees::GitRunner;
use tandem::foundry::orchestrator::Orchestrator;
use tandem::foundry::orchestrator::cleanup::{
    CLEAN_AGAIN, Cleaner, CleanupRequest, CleanupTarget, LEAVE_IT, cleanup_question_id,
};
use tandem::foundry::orchestrator::state_machine::OrchestratorError;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};

const SPRINT: &str = "s-001-demo";
const BRANCH: &str = "foundry/sprint-s-001-demo-p-001-t-001";
const NOW: f64 = 2_000_000_000.0;
const DAY: f64 = 86_400.0;

#[derive(Clone, Default)]
struct ScriptGit {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    status: Arc<Mutex<String>>,
    existing: Arc<Mutex<Vec<String>>>,
    remotes: Arc<Mutex<String>>,
    push_error: Arc<Mutex<Option<String>>>,
}

impl ScriptGit {
    fn with_remote() -> Self {
        let git = Self::default();
        *git.remotes.lock().unwrap() = "origin\n".to_string();
        git
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.join(" "))
            .collect()
    }
}

impl GitRunner for ScriptGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        _cwd: &Path,
    ) -> Result<String, GitError> {
        let mut call = vec![subcommand.as_str().to_string()];
        call.extend(args.iter().map(|a| a.to_string()));
        self.calls.lock().unwrap().push(call);
        match subcommand {
            AllowedGitSubcommand::Status => Ok(self.status.lock().unwrap().clone()),
            AllowedGitSubcommand::Remote => Ok(self.remotes.lock().unwrap().clone()),
            AllowedGitSubcommand::Branch if args.contains(&"--list") => {
                let wanted = args.last().copied().unwrap_or_default();
                let found = self.existing.lock().unwrap().iter().any(|b| b == wanted);
                Ok(if found {
                    format!("{wanted}\n")
                } else {
                    String::new()
                })
            }
            AllowedGitSubcommand::Worktree if args.first() == Some(&"remove") => {
                if let Some(path) = args.last() {
                    let _ = fs::remove_dir_all(path);
                }
                Ok(String::new())
            }
            AllowedGitSubcommand::Push => match self.push_error.lock().unwrap().clone() {
                Some(stderr) => Err(GitError::Failed {
                    subcommand: "push".into(),
                    stderr,
                }),
                None => Ok(String::new()),
            },
            _ => Ok(String::new()),
        }
    }
}

struct Fixture {
    root: PathBuf,
    factory: PathBuf,
    repo: Repo<FakeFoundryDb>,
    orchestrator: Arc<Orchestrator<FakeFoundryDb>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "me".into(),
    }
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "orchestrator".into(),
    }
}

fn agent() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    }
}

fn task() -> TaskRecord {
    TaskRecord {
        id: "p-001-demo/t-001".into(),
        spec: Some("p-001-demo".into()),
        sprint: Some(SPRINT.into()),
        code: "t-001".into(),
        title: "One".into(),
        file_path: None,
        content_hash: None,
        owned_paths: vec![],
        depends_on: vec![],
        verify_cmd: None,
        status: TaskStatus::Merged,
        objectives_done: 0,
        objectives_total: 0,
        progress_pct: 0.0,
        worktree_path: None,
        branch_name: Some(BRANCH.into()),
        retry_count: 0,
        review_rounds: 0,
        repo_id: None,
        room_id: None,
        assignee: None,
    }
}

fn pull_request(state: PrState, staging: &str) -> PullRequestRecord {
    PullRequestRecord {
        id: "pr-1".into(),
        task: Some("p-001-demo/t-001".into()),
        provider: VcsProvider::Github,
        pr_number: 7,
        url: "https://example.invalid/pr/7".into(),
        head_branch: BRANCH.into(),
        head_sha: "abc".into(),
        ci_status: "passed".into(),
        review_status: "approved".into(),
        staging_status: staging.into(),
        state,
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

async fn fixture() -> Fixture {
    let root = std::env::temp_dir().join(format!("foundry-cleanup-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("repo")).unwrap();
    let factory = bootstrap::ensure_factory_layout(&root).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
    let orchestrator = Arc::new(Orchestrator::new(repo.clone(), sync));
    Fixture {
        root,
        factory,
        repo,
        orchestrator,
    }
}

impl Fixture {
    async fn cleaning(&self) {
        let mut state = self.repo.factory_state().await.unwrap();
        state.status = FactoryStatus::Cleanup;
        state.current_spec = Some("p-001-demo".into());
        state.current_sprint = Some(SPRINT.into());
        self.repo.put(state).await.unwrap();
        self.repo.put(task()).await.unwrap();
        self.repo
            .put(pull_request(PrState::Merged, "passed"))
            .await
            .unwrap();
    }

    fn worktree(&self, name: &str) -> PathBuf {
        let path = self.factory.join("worktrees").join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn cleaner<G: GitRunner>(&self, git: G) -> Cleaner<FakeFoundryDb, G> {
        Cleaner::new(
            self.orchestrator.clone(),
            self.repo.clone(),
            git,
            self.root.join("repo"),
            self.factory.clone(),
            Arc::new(|| NOW),
        )
    }

    async fn phase(&self) -> FactoryStatus {
        self.repo.factory_state().await.unwrap().status
    }
}

fn request(actor: Actor) -> CleanupRequest {
    CleanupRequest {
        target: CleanupTarget::Sprint(SPRINT.into()),
        actor,
        waive_gates: false,
        current_job_started_at: None,
    }
}

fn age(path: &Path, seconds_old: f64) {
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs_f64(NOW - seconds_old);
    let file = fs::File::options().read(true).open(path).unwrap();
    file.set_modified(when).unwrap();
}

async fn audits(repo: &Repo<FakeFoundryDb>, action: &str) -> Vec<AuditRecord> {
    let mut found: Vec<AuditRecord> = repo.list().await.unwrap();
    found.retain(|a| a.action == action);
    found
}

#[tokio::test]
async fn a_clean_sprint_loses_its_worktrees_and_branches_and_returns_to_idle() {
    let fx = fixture().await;
    fx.cleaning().await;
    let path = fx.worktree("wt-sprint-s-001-demo-task-p-001-t-001");
    let canonical = path.canonicalize().unwrap();
    let git = ScriptGit::with_remote();
    git.existing.lock().unwrap().push(BRANCH.into());

    let (report, state) = fx
        .cleaner(git.clone())
        .cleanup(request(system()))
        .await
        .unwrap();

    assert!(!path.exists());
    assert_eq!(report.worktrees_removed, std::slice::from_ref(&canonical));
    assert_eq!(report.local_branches_deleted, [BRANCH]);
    assert_eq!(report.remote_branches_deleted, [BRANCH]);
    assert_eq!(
        git.calls(),
        [
            format!("worktree remove --force -- {}", canonical.display()),
            format!("branch --format=%(refname:short) --list {BRANCH}"),
            format!("branch -D -- {BRANCH}"),
            "remote".to_string(),
            format!("push origin --delete -- {BRANCH}"),
            "worktree prune".to_string(),
            "status --porcelain".to_string(),
        ]
    );
    assert_eq!(state.status, FactoryStatus::Idle);
    assert_eq!(state.current_sprint, None);
    assert_eq!(fx.phase().await, FactoryStatus::Idle);
    let done = audits(&fx.repo, "orchestrator.cleanup").await;
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].details["sprint"], SPRINT);
}

#[tokio::test]
async fn cleanup_waits_for_merged_pull_requests_and_a_passing_staging_check() {
    for (state, staging) in [
        (PrState::Open, "passed"),
        (PrState::Closed, "passed"),
        (PrState::Merged, "failed"),
        (PrState::Merged, "pending"),
    ] {
        let fx = fixture().await;
        fx.cleaning().await;
        fx.repo.put(pull_request(state, staging)).await.unwrap();
        let git = ScriptGit::with_remote();

        let error = fx
            .cleaner(git.clone())
            .cleanup(request(system()))
            .await
            .unwrap_err();

        assert!(
            matches!(error, OrchestratorError::PreconditionFailed(_)),
            "{state:?} {staging}: {error:?}"
        );
        assert!(git.calls().is_empty());
        assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
    }
}

#[tokio::test]
async fn a_repository_without_staging_does_not_hold_cleanup_back() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.repo
        .put(pull_request(PrState::Merged, "NOT_CONFIGURED"))
        .await
        .unwrap();
    let gate = fx
        .cleaner(ScriptGit::default())
        .delivery_gate(&CleanupTarget::Sprint(SPRINT.into()))
        .await
        .unwrap();
    assert!(gate.prs_merged && gate.staging_ok);
}

#[tokio::test]
async fn a_sprint_without_any_pull_request_is_not_delivered() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.repo.delete::<PullRequestRecord>("pr-1").await.unwrap();
    let cleaner = fx.cleaner(ScriptGit::default());

    let gate = cleaner
        .delivery_gate(&CleanupTarget::Sprint(SPRINT.into()))
        .await
        .unwrap();

    assert!(!gate.prs_merged);
    assert!(!gate.staging_ok);
    assert!(cleaner.cleanup(request(system())).await.is_err());
}

#[tokio::test]
async fn only_the_user_can_waive_the_delivery_gate_and_the_waiver_is_audited() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.repo
        .put(pull_request(PrState::Open, "pending"))
        .await
        .unwrap();
    let git = ScriptGit::default();

    let mut waived = request(system());
    waived.waive_gates = true;
    let error = fx.cleaner(git.clone()).cleanup(waived).await.unwrap_err();
    assert!(
        matches!(error, OrchestratorError::UserOnlyGate { .. }),
        "{error:?}"
    );
    assert!(git.calls().is_empty());

    let mut waived = request(user());
    waived.waive_gates = true;
    fx.cleaner(git.clone()).cleanup(waived).await.unwrap();
    assert_eq!(fx.phase().await, FactoryStatus::Idle);
    let notes = audits(&fx.repo, "orchestrator.cleanup_waiver").await;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].actor, user());
}

#[tokio::test]
async fn an_agent_cannot_start_cleanup() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.worktree("wt-sprint-s-001-demo-task-p-001-t-001");
    let git = ScriptGit::with_remote();

    let error = fx
        .cleaner(git.clone())
        .cleanup(request(agent()))
        .await
        .unwrap_err();

    assert!(
        matches!(error, OrchestratorError::ActorNotAllowed { .. }),
        "{error:?}"
    );
    assert!(git.calls().is_empty());
    assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
}

#[tokio::test]
async fn cleanup_only_runs_for_the_sprint_in_the_cleanup_phase() {
    let fx = fixture().await;
    fx.cleaning().await;
    let git = ScriptGit::default();

    let mut other = request(system());
    other.target = CleanupTarget::Sprint("s-002-other".into());
    assert!(matches!(
        fx.cleaner(git.clone()).cleanup(other).await,
        Err(OrchestratorError::NotReady(_))
    ));
    let mut state = fx.repo.factory_state().await.unwrap();
    state.status = FactoryStatus::ExecutingSprint;
    fx.repo.put(state).await.unwrap();
    assert!(matches!(
        fx.cleaner(git.clone()).cleanup(request(system())).await,
        Err(OrchestratorError::NotReady(_))
    ));
    assert!(git.calls().is_empty());
}

#[tokio::test]
async fn cleanup_never_deletes_protected_or_non_foundry_branches() {
    for branch in [
        "main",
        "trunk",
        "master",
        "HEAD",
        "feature/user-work",
        "foundry/other",
        "foundry/sprint-",
        "foundry/sprint-A",
        "foundry/sprint--x",
    ] {
        let fx = fixture().await;
        fx.cleaning().await;
        let mut corrupted = task();
        corrupted.branch_name = Some(branch.to_string());
        fx.repo.put(corrupted).await.unwrap();
        fx.worktree("wt-sprint-s-001-demo-task-p-001-t-001");
        let git = ScriptGit::with_remote();
        git.existing.lock().unwrap().push(branch.to_string());

        let error = fx
            .cleaner(git.clone())
            .cleanup(request(system()))
            .await
            .unwrap_err();

        assert!(
            matches!(error, OrchestratorError::Unsafe(_)),
            "{branch}: {error:?}"
        );
        assert!(git.calls().is_empty(), "{branch}: {:?}", git.calls());
        assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
    }
}

#[test]
fn only_sprint_and_hotfix_branches_count_as_foundry_branches() {
    for good in ["foundry/sprint-s-001-t-001", "foundry/hotfix-hf-1a2b3c4d"] {
        assert!(is_foundry_branch(good), "{good}");
    }
    for bad in [
        "",
        "main",
        "foundry/",
        "foundry/sprint-",
        "foundry/hotfix-",
        "foundry/x",
        "foundry/sprint-A",
        "foundry/sprint-a b",
        "foundry/sprint-a/../main",
        "foundry/sprint--a",
        "refs/heads/foundry/sprint-a",
        "xfoundry/sprint-a",
    ] {
        assert!(!is_foundry_branch(bad), "{bad}");
    }
}

#[test]
fn a_push_may_delete_only_foundry_branches() {
    let here = std::env::temp_dir();
    for branch in ["main", "trunk", "master", "feature/x", "foundry/other"] {
        let error = run_git(
            AllowedGitSubcommand::Push,
            &["origin", "--delete", "--", branch],
            &here,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            matches!(error, GitError::Refused { .. }),
            "{branch}: {error:?}"
        );
    }
    for args in [
        &["origin", "--delete", "main"][..],
        &["origin", "--delete", "--", "foundry/sprint-a", "main"],
        &["--delete", "origin", "--", "foundry/sprint-a"],
        &["origin", "--force", "--", "foundry/sprint-a"],
        &["origin", "--delete"],
    ] {
        let error = run_git(
            AllowedGitSubcommand::Push,
            args,
            &here,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            matches!(error, GitError::Refused { .. }),
            "{args:?}: {error:?}"
        );
    }
}

fn outside(fx: &Fixture) -> PathBuf {
    let path = fx.root.join("elsewhere");
    fs::create_dir_all(&path).unwrap();
    path
}

#[tokio::test]
async fn cleanup_refuses_worktree_outside_factory_dir() {
    type Case = Box<dyn Fn(&Fixture) -> String>;
    let cases: Vec<Case> = vec![
        Box::new(|fx| outside(fx).display().to_string()),
        Box::new(|fx| fx.root.display().to_string()),
        Box::new(|fx| fx.factory.join("worktrees").display().to_string()),
        Box::new(|fx| {
            fx.worktree("wt-real")
                .join("..")
                .join("..")
                .join("..")
                .display()
                .to_string()
        }),
        Box::new(|fx| {
            let target = outside(fx);
            let link = fx.factory.join("worktrees").join("wt-link");
            symlink(&target, &link).unwrap();
            link.display().to_string()
        }),
        Box::new(|_| "relative/wt".to_string()),
    ];
    for (n, case) in cases.iter().enumerate() {
        let fx = fixture().await;
        fx.cleaning().await;
        let mut recorded = task();
        recorded.worktree_path = Some(case(&fx));
        fx.repo.put(recorded).await.unwrap();
        let git = ScriptGit::with_remote();

        let error = fx
            .cleaner(git.clone())
            .cleanup(request(system()))
            .await
            .unwrap_err();

        assert!(
            matches!(error, OrchestratorError::Unsafe(_)),
            "case {n}: {error:?}"
        );
        assert!(git.calls().is_empty(), "case {n}: {:?}", git.calls());
        assert!(outside(&fx).exists());
        assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
    }
}

#[tokio::test]
async fn dirty_porcelain_blocks_completed_status() {
    let fx = fixture().await;
    fx.cleaning().await;
    let git = ScriptGit::default();
    *git.status.lock().unwrap() = " M src/lib.rs\n?? scratch.txt\n".to_string();

    let error = fx
        .cleaner(git.clone())
        .cleanup(request(system()))
        .await
        .unwrap_err();

    let OrchestratorError::Git(report) = error else {
        panic!("expected a git report");
    };
    assert!(
        report.contains("src/lib.rs") && report.contains("scratch.txt"),
        "{report}"
    );
    assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
    assert_eq!(
        fx.repo
            .factory_state()
            .await
            .unwrap()
            .current_sprint
            .as_deref(),
        Some(SPRINT)
    );
    let blocked = audits(&fx.repo, "orchestrator.cleanup_blocked").await;
    assert_eq!(blocked.len(), 1);
    assert!(audits(&fx.repo, "orchestrator.cleanup").await.is_empty());
}

#[tokio::test]
async fn a_remote_branch_that_is_already_gone_is_not_a_failure_but_other_errors_are_reported() {
    let fx = fixture().await;
    fx.cleaning().await;
    let git = ScriptGit::with_remote();
    *git.push_error.lock().unwrap() =
        Some("error: unable to delete 'x': remote ref does not exist".into());
    let (report, _) = fx
        .cleaner(git.clone())
        .cleanup(request(system()))
        .await
        .unwrap();
    assert!(report.remote_branches_deleted.is_empty());
    assert!(report.remote_failures.is_empty());

    let fx = fixture().await;
    fx.cleaning().await;
    let git = ScriptGit::with_remote();
    *git.push_error.lock().unwrap() = Some("fatal: Authentication failed".into());
    let (report, _) = fx.cleaner(git).cleanup(request(system())).await.unwrap();
    assert_eq!(report.remote_failures.len(), 1);
    assert!(report.remote_failures[0].contains(BRANCH));
    assert_eq!(fx.phase().await, FactoryStatus::Idle);
}

#[tokio::test]
async fn without_a_remote_nothing_is_pushed() {
    let fx = fixture().await;
    fx.cleaning().await;
    let git = ScriptGit::default();

    fx.cleaner(git.clone())
        .cleanup(request(system()))
        .await
        .unwrap();

    assert!(git.calls().iter().all(|c| !c.starts_with("push")));
}

#[tokio::test]
async fn old_artifacts_and_scratch_files_are_purged_by_the_retention_rule() {
    let fx = fixture().await;
    fx.cleaning().await;
    let artifacts = fx.factory.join("artifacts");
    let tmp = fx.factory.join("tmp");
    fs::create_dir_all(&artifacts).unwrap();
    fs::create_dir_all(&tmp).unwrap();
    let make = |dir: &Path, name: &str, old: f64| {
        let path = dir.join(name);
        fs::write(&path, "x").unwrap();
        age(&path, old);
        path
    };
    let week_old = make(&artifacts, "week", 7.0 * DAY);
    let almost_week = make(&artifacts, "almost-week", 7.0 * DAY - 60.0);
    let before_job = make(&artifacts, "before-job", 3.0 * DAY);
    let after_job = make(&artifacts, "after-job", 60.0);
    let scratch = make(&tmp, "scratch", 5.0);
    let mut cleanup = request(system());
    cleanup.current_job_started_at = Some(NOW - DAY);

    let (report, _) = fx
        .cleaner(ScriptGit::default())
        .cleanup(cleanup)
        .await
        .unwrap();

    assert!(!week_old.exists());
    assert!(!before_job.exists());
    assert!(
        !almost_week.exists(),
        "older than the current job, so it goes"
    );
    assert!(after_job.exists());
    assert!(!scratch.exists());
    assert_eq!(report.artifacts_purged, 3);
    assert_eq!(report.tmp_purged, 1);
}

#[tokio::test]
async fn without_a_current_job_only_artifacts_at_least_seven_days_old_go() {
    let fx = fixture().await;
    fx.cleaning().await;
    let artifacts = fx.factory.join("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let old = artifacts.join("old");
    let recent = artifacts.join("recent");
    for (path, seconds) in [(&old, 7.0 * DAY), (&recent, 7.0 * DAY - 1.0)] {
        fs::write(path, "x").unwrap();
        age(path, seconds);
    }

    fx.cleaner(ScriptGit::default())
        .cleanup(request(system()))
        .await
        .unwrap();

    assert!(!old.exists());
    assert!(recent.exists());
}

#[tokio::test]
async fn a_symlink_in_an_artifact_directory_stops_cleanup_before_anything_is_deleted() {
    let fx = fixture().await;
    fx.cleaning().await;
    let artifacts = fx.factory.join("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let victim = fx.root.join("victim.txt");
    fs::write(&victim, "keep").unwrap();
    symlink(&victim, artifacts.join("link")).unwrap();
    let old = artifacts.join("old");
    fs::write(&old, "x").unwrap();
    age(&old, 30.0 * DAY);
    let git = ScriptGit::with_remote();

    let error = fx
        .cleaner(git.clone())
        .cleanup(request(system()))
        .await
        .unwrap_err();

    assert!(matches!(error, OrchestratorError::Unsafe(_)), "{error:?}");
    assert!(victim.exists() && old.exists());
    assert!(git.calls().is_empty());
    assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
}

#[tokio::test]
async fn a_symlinked_artifact_root_is_refused() {
    let fx = fixture().await;
    fx.cleaning().await;
    let target = fx.root.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep.txt"), "x").unwrap();
    symlink(&target, fx.factory.join("tmp")).unwrap();

    let error = fx
        .cleaner(ScriptGit::default())
        .cleanup(request(system()))
        .await
        .unwrap_err();

    assert!(matches!(error, OrchestratorError::Unsafe(_)), "{error:?}");
    assert!(target.join("keep.txt").exists());
}

#[tokio::test]
async fn a_finished_hotfix_is_cleaned_and_the_interrupted_sprint_resumes() {
    let fx = fixture().await;
    let mut state = fx.repo.factory_state().await.unwrap();
    state.status = FactoryStatus::HotfixPreempt;
    state.current_sprint = Some("hf-1a2b3c4d".into());
    state.preempt_stack.push(PreemptFrame {
        sprint_id: Some(SPRINT.into()),
        spec_id: Some("p-001-demo".into()),
        paused_tasks: vec![],
        paused_at: 1.0,
        phase: Some(FactoryStatus::ExecutingSprint),
        hotfix_id: Some("hf-1a2b3c4d".into()),
        checkpoints: Vec::new(),
    });
    fx.repo.put(state).await.unwrap();
    let mut paused = AgentSlot {
        role: None,
        id: "slot-1".into(),
        slot_index: 1,
        dwarf_name: "D".into(),
        dwarf_role: "Mason".into(),
        tech_role: "backend".into(),
        status: SlotStatus::PausedHotfix,
        current_task: None,
        pid: None,
        heartbeat_at: None,
        room: "forge".into(),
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
    };
    paused.last_task = Some("p-001-demo/t-001".into());
    fx.repo.put(paused).await.unwrap();
    let hotfix_branch = "foundry/hotfix-hf-1a2b3c4d";
    let mut pr = pull_request(PrState::Merged, "passed");
    pr.task = None;
    pr.head_branch = hotfix_branch.into();
    fx.repo.put(pr).await.unwrap();
    let path = fx.worktree("wt-hotfix-hf-1a2b3c4d").canonicalize().unwrap();
    let git = ScriptGit::with_remote();
    git.existing.lock().unwrap().push(hotfix_branch.into());

    let mut cleanup = request(system());
    cleanup.target = CleanupTarget::Hotfix("hf-1a2b3c4d".into());
    let (report, state) = fx.cleaner(git.clone()).cleanup(cleanup).await.unwrap();

    assert_eq!(report.worktrees_removed, [path]);
    assert_eq!(report.local_branches_deleted, [hotfix_branch]);
    assert_eq!(state.status, FactoryStatus::ExecutingSprint);
    assert_eq!(state.current_sprint.as_deref(), Some(SPRINT));
    assert!(state.preempt_stack.is_empty());
    let slot: AgentSlot = fx.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(slot.status, SlotStatus::IdlePub);
}

#[tokio::test]
async fn hotfix_cleanup_needs_that_hotfix_on_top_of_the_stack() {
    let fx = fixture().await;
    fx.cleaning().await;
    let mut cleanup = request(system());
    cleanup.target = CleanupTarget::Hotfix("hf-1a2b3c4d".into());
    assert!(matches!(
        fx.cleaner(ScriptGit::default()).cleanup(cleanup).await,
        Err(OrchestratorError::NotReady(_))
    ));
}

/// The host's hardened git, except that it may reach a remote on local disk: the
/// only remote this test has. Production keeps `protocol.file.allow=never`.
struct LocalRemoteGit;

impl GitRunner for LocalRemoteGit {
    fn run(
        &self,
        subcommand: AllowedGitSubcommand,
        args: &[&str],
        cwd: &Path,
    ) -> Result<String, GitError> {
        let config: Vec<&str> = HARDENED_CONFIG
            .iter()
            .copied()
            .filter(|setting| *setting != "protocol.file.allow=never")
            .collect();
        run_git_with_config(&config, subcommand, args, cwd, Duration::from_secs(15))
    }
}

fn real_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[tokio::test]
async fn a_real_repository_and_remote_end_up_without_foundry_branches_or_worktrees() {
    let fx = fixture().await;
    fx.cleaning().await;
    let repo = fx.root.join("repo");
    let remote = fx.root.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    real_git(&remote, &["init", "-q", "--bare", "-b", "trunk"]);
    real_git(&repo, &["init", "-q", "-b", "trunk"]);
    fs::write(repo.join("a.txt"), "a").unwrap();
    real_git(&repo, &["add", "a.txt"]);
    real_git(&repo, &["commit", "-q", "-m", "first"]);
    real_git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    real_git(&repo, &["push", "-q", "origin", "trunk"]);
    real_git(&repo, &["branch", "feature/user-work"]);
    real_git(&repo, &["push", "-q", "origin", "feature/user-work"]);
    let path = fx
        .factory
        .join("worktrees/wt-sprint-s-001-demo-task-p-001-t-001");
    real_git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            BRANCH,
            "--",
            path.to_str().unwrap(),
            "trunk",
        ],
    );
    real_git(&path, &["push", "-q", "origin", BRANCH]);

    let (report, state) = fx
        .cleaner(LocalRemoteGit)
        .cleanup(request(system()))
        .await
        .unwrap();

    assert_eq!(report.local_branches_deleted, [BRANCH]);
    assert_eq!(report.remote_branches_deleted, [BRANCH]);
    assert_eq!(state.status, FactoryStatus::Idle);
    assert!(!path.exists());
    let worktrees = real_git(&repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
    let local = real_git(&repo, &["branch", "--format=%(refname:short)"]);
    assert!(local.contains("trunk") && local.contains("feature/user-work"));
    assert!(!local.contains("foundry/"));
    let remote_refs = real_git(&remote, &["branch", "--format=%(refname:short)"]);
    assert!(remote_refs.contains("trunk") && remote_refs.contains("feature/user-work"));
    assert!(!remote_refs.contains("foundry/"));
}

const NEW_BRANCH: &str = "foundry/sprint-s-001-demo/p-001-t-001";

#[tokio::test]
async fn the_coding_and_review_worktrees_of_the_new_layout_are_cleaned() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.repo
        .update::<TaskRecord>("p-001-demo/t-001", |t| {
            t.branch_name = Some(NEW_BRANCH.into())
        })
        .await
        .unwrap();
    let mut pull = pull_request(PrState::Merged, "passed");
    pull.head_branch = NEW_BRANCH.into();
    fx.repo.put(pull).await.unwrap();
    let coding = fx
        .worktree("coding/s-001-demo-p-001-t-001")
        .canonicalize()
        .unwrap();
    let review = fx.worktree("review/pr-7").canonicalize().unwrap();
    let git = ScriptGit::with_remote();
    git.existing.lock().unwrap().push(NEW_BRANCH.into());

    let (report, state) = fx
        .cleaner(git.clone())
        .cleanup(request(system()))
        .await
        .unwrap();

    let mut removed = report.worktrees_removed.clone();
    removed.sort();
    let mut expected = vec![coding.clone(), review.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert_eq!(report.local_branches_deleted, [NEW_BRANCH]);
    assert_eq!(state.status, FactoryStatus::Idle);
    let done = audits(&fx.repo, "orchestrator.cleanup").await;
    assert_eq!(
        done[0].details["worktrees"].as_array().unwrap().len(),
        2,
        "each removal is audited"
    );
}

#[tokio::test]
async fn a_branch_with_an_open_pull_request_survives_even_a_waived_cleanup() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.repo
        .put(pull_request(PrState::Open, "pending"))
        .await
        .unwrap();
    let git = ScriptGit::with_remote();
    git.existing.lock().unwrap().push(BRANCH.into());
    let mut waived = request(user());
    waived.waive_gates = true;

    let (report, _) = fx
        .cleaner(git.clone())
        .with_base_branch("main".into())
        .cleanup(waived)
        .await
        .unwrap();

    assert_eq!(report.branches_kept, [BRANCH]);
    assert!(report.local_branches_deleted.is_empty());
    assert!(report.remote_branches_deleted.is_empty());
    assert!(
        git.calls()
            .iter()
            .all(|c| !c.contains("-D") && !c.contains("--delete")),
        "{:?}",
        git.calls()
    );
}

#[tokio::test]
async fn the_base_branch_is_never_deleted() {
    let fx = fixture().await;
    fx.cleaning().await;
    fx.repo
        .update::<TaskRecord>("p-001-demo/t-001", |t| t.branch_name = Some("main".into()))
        .await
        .unwrap();
    let git = ScriptGit::with_remote();
    git.existing.lock().unwrap().push("main".into());

    let refused = fx
        .cleaner(git.clone())
        .with_base_branch("main".into())
        .cleanup(request(system()))
        .await;

    assert!(
        matches!(refused, Err(OrchestratorError::Unsafe(_))),
        "{refused:?}"
    );
    assert!(
        git.calls().iter().all(|c| !c.contains("main")),
        "{:?}",
        git.calls()
    );
    assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
}

#[tokio::test]
async fn a_leftover_worktree_keeps_the_factory_in_cleanup_and_is_asked_about() {
    let fx = fixture().await;
    fx.cleaning().await;
    let stray = fx.worktree("coding/s-009-other-p-009-t-001");

    let blocked = fx
        .cleaner(ScriptGit::with_remote())
        .cleanup(request(system()))
        .await;

    assert!(
        matches!(blocked, Err(OrchestratorError::Git(_))),
        "{blocked:?}"
    );
    assert_eq!(fx.phase().await, FactoryStatus::Cleanup);
    assert!(
        stray.is_dir(),
        "a worktree that is not the sprint's is left alone"
    );
    let question: QuestionRecord = fx
        .repo
        .get(&cleanup_question_id(SPRINT))
        .await
        .unwrap()
        .expect("a question lists what is left");
    assert_eq!(question.status, QuestionStatus::Pending);
    assert_eq!(question.options, [CLEAN_AGAIN, LEAVE_IT]);
    assert!(
        question.prompt.contains("s-009-other-p-009-t-001"),
        "{}",
        question.prompt
    );
    assert_eq!(
        audits(&fx.repo, "orchestrator.cleanup_blocked").await.len(),
        1
    );
}

#[tokio::test]
async fn a_linked_coding_folder_is_refused_before_anything_is_removed() {
    let fx = fixture().await;
    fx.cleaning().await;
    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "mine\n").unwrap();
    let worktrees = fx.factory.join("worktrees");
    let _ = fs::remove_dir_all(worktrees.join("coding"));
    symlink(&outside, worktrees.join("coding")).unwrap();
    let git = ScriptGit::with_remote();

    let refused = fx.cleaner(git.clone()).cleanup(request(system())).await;

    assert!(
        matches!(refused, Err(OrchestratorError::Unsafe(_))),
        "{refused:?}"
    );
    assert!(outside.join("precious.txt").is_file());
    assert!(
        git.calls()
            .iter()
            .all(|c| !c.starts_with("worktree remove")),
        "{:?}",
        git.calls()
    );
}

#[tokio::test]
async fn a_due_cleanup_runs_once_and_waits_while_its_question_is_open() {
    let fx = fixture().await;
    let cleaner = fx.cleaner(ScriptGit::with_remote());
    assert!(
        cleaner.clean_if_due().await.unwrap().is_none(),
        "not in CLEANUP"
    );
    fx.cleaning().await;
    let stray = fx.worktree("coding/s-009-other-p-009-t-001");

    assert!(cleaner.clean_if_due().await.is_err());
    assert!(
        cleaner.clean_if_due().await.unwrap().is_none(),
        "the open question holds it"
    );
    assert_eq!(
        audits(&fx.repo, "orchestrator.cleanup_blocked").await.len(),
        1
    );

    fs::remove_dir_all(&stray).unwrap();
    let user = user();
    fx.repo
        .answer_question(&cleanup_question_id(SPRINT), CLEAN_AGAIN, user)
        .await
        .unwrap();
    assert!(cleaner.clean_if_due().await.unwrap().is_some());
    assert_eq!(fx.phase().await, FactoryStatus::Idle);
}

#[tokio::test]
async fn a_cleanup_left_to_the_user_is_not_run_again() {
    let fx = fixture().await;
    fx.cleaning().await;
    let cleaner = fx.cleaner(ScriptGit::with_remote());
    let _stray = fx.worktree("coding/s-009-other-p-009-t-001");
    assert!(cleaner.clean_if_due().await.is_err());
    fx.repo
        .answer_question(&cleanup_question_id(SPRINT), LEAVE_IT, user())
        .await
        .unwrap();

    assert!(cleaner.clean_if_due().await.unwrap().is_none());
    assert_eq!(
        audits(&fx.repo, "orchestrator.cleanup_blocked").await.len(),
        1
    );
}
