//! The delivery loop: takes a task whose coder has finished to a pull request that
//! is approved and green, then stops for the user's `/merge`.
//!
//! Each step is recorded before it acts:
//! 1. The host runs the confirmed checks in the coding worktree. A failure goes
//!    back to the coder, and nothing is pushed.
//! 2. The work is committed (hooks off) and pushed to the task's `foundry/` branch;
//!    the first push opens the request (`PR_OPEN`).
//! 3. A reviewer reads the pushed commit in a review worktree (`IN_REVIEW`). Only
//!    the verdict of that reviewer run, for that commit, is recorded as a
//!    `review_cycle`. Blocking findings are posted on the request and go back to
//!    the coder (`REMEDIATING`), and the loop starts again from step 1.
//! 4. CI is polled for the reviewed commit (`WAITING_CI`). A failure's log goes to
//!    the coder, and the loop starts again.
//! 5. Green CI on the reviewed commit: `MERGE_READY`, and a card tells the user.
//!
//! The circuit breakers allow `review_cycle_cap` review fixes and `ci_fix_cap`
//! check or CI fixes. The failure after the last allowed fix, or anything else the
//! loop cannot handle, sets `BLOCKED_USER` with an `ESCALATED` question, and every
//! slot the task held is free again.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::auto_merge;
use super::kb_resolver::{KbResolver, Settled};
use super::preempt::ORCHESTRATOR_SLOT;
use super::scheduler::answers_for;
use super::state_machine::OrchestratorError;
use super::supervisor::{DeliveryFuture, TaskDelivery, ask_the_user, claim_slot, release_slot};
use super::vcs_poller::pull_request_id;
use crate::factory::argv::{has_control_chars, wraps_a_shell};
use crate::factory::broker::checks::{CheckOutcome, CommandWrap, run_command_lists};
use crate::foundry::checks_sandbox::{self, SandboxStatus};
use crate::foundry::config::FactoryConfig;
use crate::foundry::forge::{
    AuditedForge, CreatePrRequest, ForgeClient, ForgeError, ReviewPayload, ReviewVerdict as Posted,
    inbound_log,
};
use crate::foundry::git::GitManager;
use crate::foundry::git::worktrees::{GitRunner, Worktree};
use crate::foundry::runner::events::Finding;
use crate::foundry::runner::session::{RunOutcome, WorkerRunner, WorkerSpec};
use crate::foundry::runner::{AgentRunner, RunStatus};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};
use crate::prs::{CiFailureKind, CiStatus, VcsProvider as ForgeProvider};

/// The confirmed checks, in the Foundry's directory.
pub const CHECKS_FILE: &str = "checks.toml";
const MAX_CHECKS_BYTES: u64 = 64 * 1024;
const MAX_COMMANDS: usize = 16;
const MAX_ARGS: usize = 32;
const MAX_ARG_CHARS: usize = 1024;
const DEFAULT_CHECK_TIMEOUT_SECS: u64 = 900;
const MAX_CHECK_TIMEOUT_SECS: u64 = 3600;
/// How much of a failure an escalation question quotes.
const PENDING: &str = "PENDING";

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

fn forge_error(error: ForgeError) -> OrchestratorError {
    OrchestratorError::NotReady(format!("the forge refused: {error}"))
}

fn joined(error: tokio::task::JoinError) -> OrchestratorError {
    OrchestratorError::Git(error.to_string())
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "delivery".to_string(),
    }
}

/// What the host's checks said about a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecksReport {
    Passed {
        summary: String,
    },
    /// The coder's work fails them: it goes back to the coder.
    Failed {
        summary: String,
    },
    /// They could not be run at all, which no coder can fix.
    Unusable {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRunReport {
    pub report: ChecksReport,
    pub sandboxed: bool,
    pub sandbox: String,
    pub warning: Option<String>,
    pub network: bool,
}

pub trait HostChecks: Send + Sync + 'static {
    fn run(&self, worktree: &Path, attempt: u32) -> ChecksReport;

    fn run_detailed(&self, worktree: &Path, attempt: u32) -> CheckRunReport {
        CheckRunReport {
            report: self.run(worktree, attempt),
            sandboxed: false,
            sandbox: "unknown".to_string(),
            warning: None,
            network: false,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChecksFile {
    #[serde(default)]
    test: Vec<Vec<String>>,
    #[serde(default)]
    lint: Vec<Vec<String>>,
    #[serde(default = "default_check_timeout")]
    timeout_secs: u64,
    #[serde(default)]
    confirmed_by: Option<String>,
    #[serde(default)]
    network: bool,
}

fn default_check_timeout() -> u64 {
    DEFAULT_CHECK_TIMEOUT_SECS
}

/// The commands of a confirmed checks file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedCommands {
    pub test: Vec<Vec<String>>,
    pub lint: Vec<Vec<String>>,
    pub timeout: Duration,
    pub network: bool,
}

type SandboxProbeFn = Arc<dyn Fn() -> SandboxStatus + Send + Sync>;

/// The checks the user confirmed in `.factory/checks.toml`: `test` and `lint`
/// argument lists (never a shell line), `timeout_secs`, optional `network`
/// (default off; loopback only), and `confirmed_by`. The file is read before
/// every run, so an edit applies to the next push.
pub struct ConfirmedChecksFile {
    factory_dir: PathBuf,
    sandbox_probe: SandboxProbeFn,
}

impl ConfirmedChecksFile {
    pub fn new(factory_dir: impl Into<PathBuf>) -> Self {
        Self {
            factory_dir: factory_dir.into(),
            sandbox_probe: Arc::new(checks_sandbox::probe),
        }
    }

    pub fn with_sandbox_probe<F>(mut self, probe: F) -> Self
    where
        F: Fn() -> SandboxStatus + Send + Sync + 'static,
    {
        self.sandbox_probe = Arc::new(probe);
        self
    }

    /// `None` when there is no file.
    pub fn load(&self) -> Result<Option<ConfirmedCommands>, String> {
        let path = self.factory_dir.join(CHECKS_FILE);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("{CHECKS_FILE} must be a plain file"));
        }
        if meta.len() > MAX_CHECKS_BYTES {
            return Err(format!("{CHECKS_FILE} is over 64 KiB"));
        }
        let mut text = String::new();
        fs::File::open(&path)
            .and_then(|file| file.take(MAX_CHECKS_BYTES).read_to_string(&mut text))
            .map_err(|e| e.to_string())?;
        let file: ChecksFile = toml::from_str(&text).map_err(|e| e.message().to_string())?;
        if file
            .confirmed_by
            .as_deref()
            .is_none_or(|by| by.trim().is_empty())
        {
            return Err(format!("{CHECKS_FILE} is not confirmed: set confirmed_by"));
        }
        if !(1..=MAX_CHECK_TIMEOUT_SECS).contains(&file.timeout_secs) {
            return Err("timeout_secs must be 1 to 3600".into());
        }
        if file.test.len() + file.lint.len() > MAX_COMMANDS {
            return Err(format!("at most {MAX_COMMANDS} commands"));
        }
        for argv in file.test.iter().chain(&file.lint) {
            if argv.is_empty()
                || argv.len() > MAX_ARGS
                || argv
                    .iter()
                    .any(|a| a.is_empty() || a.chars().count() > MAX_ARG_CHARS)
                || has_control_chars(argv)
            {
                return Err("each command is a short list of non-empty arguments".into());
            }
            if wraps_a_shell(argv) {
                return Err("a command may not run a shell".into());
            }
        }
        Ok(Some(ConfirmedCommands {
            test: file.test,
            lint: file.lint,
            timeout: Duration::from_secs(file.timeout_secs),
            network: file.network,
        }))
    }
}

impl HostChecks for ConfirmedChecksFile {
    fn run(&self, worktree: &Path, attempt: u32) -> ChecksReport {
        self.run_detailed(worktree, attempt).report
    }

    fn run_detailed(&self, worktree: &Path, attempt: u32) -> CheckRunReport {
        let commands = match self.load() {
            Ok(Some(commands)) => commands,
            Ok(None) => {
                return CheckRunReport {
                    report: ChecksReport::Passed {
                        summary: format!("no {CHECKS_FILE}: CI is the only check"),
                    },
                    sandboxed: false,
                    sandbox: "none".to_string(),
                    warning: None,
                    network: false,
                };
            }
            Err(reason) => {
                return CheckRunReport {
                    report: ChecksReport::Unusable { reason },
                    sandboxed: false,
                    sandbox: "none".to_string(),
                    warning: None,
                    network: false,
                };
            }
        };
        let name = worktree
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "worktree".into());
        let artifacts = self.factory_dir.join("logs").join(format!("checks-{name}"));
        let _ = fs::create_dir_all(&artifacts);

        let (sandboxed, sandbox_label, warning, outcomes, private_tmp) = match (self.sandbox_probe)(
        ) {
            SandboxStatus::Available(kind) => {
                let tmp = std::env::temp_dir().join(format!(
                    "foundry-checks-tmp-{}-{}",
                    std::process::id(),
                    uuid::Uuid::new_v4().simple()
                ));
                if let Err(err) = fs::create_dir_all(&tmp) {
                    return CheckRunReport {
                        report: ChecksReport::Unusable {
                            reason: format!("failed to create check temp dir: {err}"),
                        },
                        sandboxed: false,
                        sandbox: "none".to_string(),
                        warning: None,
                        network: commands.network,
                    };
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700));
                }
                let policy = checks_sandbox::default_policy(worktree, &tmp, commands.network);
                let label = kind.label().to_string();
                record_sandbox_log(&artifacts, attempt, "start", &label, commands.network, None);
                let wrap_fn = |argv: &[String]| {
                    checks_sandbox::wrap(kind, &policy, argv)
                        .map(|w| CommandWrap {
                            program: w.program,
                            args: w.args,
                            env_overrides: w.env_overrides,
                        })
                        .map_err(|e| e.to_string())
                };
                let res = run_command_lists(
                    &commands.test,
                    &commands.lint,
                    commands.timeout,
                    worktree,
                    &artifacts,
                    attempt,
                    Some(&wrap_fn),
                );
                (true, label, None, res, Some(tmp))
            }
            SandboxStatus::Unavailable { reason } => {
                let warn = format!(
                    "Checks ran without an OS sandbox because {reason}. Install or enable a supported sandbox to isolate host checks."
                );
                record_sandbox_log(
                    &artifacts,
                    attempt,
                    "start",
                    "unsandboxed",
                    commands.network,
                    Some(&warn),
                );
                let res = run_command_lists(
                    &commands.test,
                    &commands.lint,
                    commands.timeout,
                    worktree,
                    &artifacts,
                    attempt,
                    None,
                );
                (false, "unsandboxed".to_string(), Some(warn), res, None)
            }
        };

        if let Some(tmp) = private_tmp {
            let _ = fs::remove_dir_all(tmp);
        }

        record_sandbox_log(
            &artifacts,
            attempt,
            "end",
            &sandbox_label,
            commands.network,
            warning.as_deref(),
        );

        let rep = match outcomes {
            Ok(outcomes) => report(
                &outcomes,
                sandboxed.then_some(sandbox_label.as_str()),
                commands.network,
            ),
            Err(error) => ChecksReport::Unusable {
                reason: error.to_string(),
            },
        };
        CheckRunReport {
            report: rep,
            sandboxed,
            sandbox: sandbox_label,
            warning,
            network: commands.network,
        }
    }
}

fn record_sandbox_log(
    artifacts: &Path,
    attempt: u32,
    phase: &str,
    sandbox: &str,
    network: bool,
    warning: Option<&str>,
) {
    use std::io::Write;
    let log = artifacts.join("sandbox.log");
    if let Ok(meta) = fs::symlink_metadata(&log)
        && meta.file_type().is_symlink()
    {
        return;
    }
    let line = match warning {
        Some(w) => {
            let clean: String = w
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            format!(
                "attempt={attempt} phase={phase} sandbox={sandbox} network={network} warning={clean}\n"
            )
        }
        None => format!("attempt={attempt} phase={phase} sandbox={sandbox} network={network}\n"),
    };
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn looks_like_sandbox_denial(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "Operation not permitted",
        "PermissionError",
        "Permission denied",
        "Read-only file system",
        "EPERM",
        "EACCES",
        "EROFS",
    ];
    MARKERS.iter().any(|m| text.contains(m))
}

fn report(outcomes: &[CheckOutcome], sandbox: Option<&str>, network: bool) -> ChecksReport {
    if let Some(wrapped) = outcomes.iter().find(|o| o.wrap_failed) {
        return ChecksReport::Unusable {
            reason: wrapped
                .error
                .clone()
                .unwrap_or_else(|| "failed to wrap check command in sandbox".to_string()),
        };
    }
    let failed: Vec<String> = outcomes
        .iter()
        .filter(|o| !o.passed())
        .map(|o| {
            let why = if o.timed_out {
                "timed out".to_string()
            } else if o.log_cap_exceeded {
                "wrote too much output".to_string()
            } else if let Some(error) = &o.error {
                format!("could not run: {error}")
            } else {
                format!(
                    "exited {}",
                    o.exit_code.map_or("-".into(), |c| c.to_string())
                )
            };
            let body = o.summary.as_deref().unwrap_or_default();
            let note = match sandbox {
                Some(label) if looks_like_sandbox_denial(body) => format!(
                    "\n[sandbox] This failure may be caused by the host check sandbox ({label}, network={network}). Check whether the command needs network = true in .factory/checks.toml or extra access rather than modifying honest code."
                ),
                _ => String::new(),
            };
            format!("`{}` {why}:\n{body}{note}", o.argv.join(" "))
        })
        .collect();
    if failed.is_empty() {
        ChecksReport::Passed {
            summary: format!("{} check(s) passed", outcomes.len()),
        }
    } else {
        ChecksReport::Failed {
            summary: inbound_log(&failed.join("\n")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeliveryConfig {
    /// The branch requests are opened against.
    pub base_branch: String,
    pub review_cycle_cap: u32,
    /// Fixes of failing host checks and of failing CI, together.
    pub ci_fix_cap: u32,
    pub ci_poll: Duration,
    /// How long CI may stay pending before the user is asked.
    pub ci_timeout: Duration,
    /// How often a busy slot is asked for again.
    pub tick: Duration,
}

impl DeliveryConfig {
    pub fn new(config: &FactoryConfig, base_branch: String) -> Self {
        Self {
            base_branch,
            review_cycle_cap: config.review_cycle_cap,
            ci_fix_cap: config.ci_fix_cap,
            ci_poll: Duration::from_secs(30),
            ci_timeout: Duration::from_secs(3 * 3600),
            tick: Duration::from_secs(2),
        }
    }
}

/// How a delivery ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivered {
    /// The request (its record id) waits for the user's `/merge`.
    MergeReady(String),
    /// The task waits for the user's answer to this question.
    Escalated(String),
    /// A fix run asked this question: the task waits for its answer, or runs
    /// again with it when the knowledgebase answered.
    Asked(String),
    /// The request (its record id) was merged while the run was working on it.
    Merged(String),
}

/// Where the next pass of the loop stands.
enum Next {
    Again,
    Done(Delivered),
}

struct Pull {
    number: u64,
    id: String,
    url: String,
}

struct Job {
    task: TaskRecord,
    worktree: PathBuf,
    branch: String,
    pull: Option<Pull>,
    review_fixes: u32,
    ci_fixes: u32,
    infra_reruns: u32,
    attempt: u32,
    rounds: u32,
    summary: Option<String>,
}

pub struct Delivery<D: FoundryDb, R: AgentRunner + 'static, F: ForgeClient, G: GitRunner + 'static>
{
    repo: Repo<D>,
    workers: Arc<WorkerRunner<D, R>>,
    forge: Arc<F>,
    audited: AuditedForge<D, F>,
    git: Arc<GitManager<G>>,
    checks: Arc<dyn HostChecks>,
    config: DeliveryConfig,
    kb: Option<Arc<KbResolver<D>>>,
    /// Where the settings are, to tell whether the request is merged without asking.
    factory_dir: Option<PathBuf>,
}

impl<D: FoundryDb, R: AgentRunner + 'static, F: ForgeClient, G: GitRunner + 'static>
    Delivery<D, R, F, G>
{
    pub fn new(
        repo: Repo<D>,
        workers: Arc<WorkerRunner<D, R>>,
        forge: Arc<F>,
        git: Arc<GitManager<G>>,
        checks: Arc<dyn HostChecks>,
        config: DeliveryConfig,
    ) -> Self {
        Self {
            audited: AuditedForge::new(repo.clone(), forge.clone(), system()),
            repo,
            workers,
            forge,
            git,
            checks,
            config,
            kb: None,
            factory_dir: None,
        }
    }

    /// A decision a fix run raises is looked up in the knowledgebase first, unless
    /// it is destructive or critical.
    pub fn with_kb(mut self, kb: Arc<KbResolver<D>>) -> Self {
        self.kb = Some(kb);
        self
    }

    /// Reads the settings in `factory_dir`, so the ready card says who merges next.
    pub fn with_settings(mut self, factory_dir: PathBuf) -> Self {
        self.factory_dir = Some(factory_dir);
        self
    }

    /// Delivers `task`, whose coder has just finished in `worktree`. Anything that
    /// stops the loop early is escalated to the user.
    pub async fn deliver_task(
        &self,
        task: &str,
        worktree: &Worktree,
    ) -> Result<Delivered, OrchestratorError> {
        let record = self
            .repo
            .get::<TaskRecord>(task)
            .await
            .map_err(storage)?
            .ok_or_else(|| OrchestratorError::NotReady(format!("no task {task}")))?;
        let pulls: Vec<PullRequestRecord> = self.repo.list().await.map_err(storage)?;
        // A task already merged keeps its request, so that the run ends at once.
        let wanted = match record.status {
            TaskStatus::Merged => PrState::Merged,
            _ => PrState::Open,
        };
        let pull = pulls
            .into_iter()
            .find(|p| {
                p.task.as_deref() == Some(task)
                    && p.state == wanted
                    && p.head_branch == worktree.branch
            })
            .map(|p| Pull {
                number: p.pr_number,
                id: p.id,
                url: p.url,
            });
        let mut job = Job {
            worktree: worktree.path.clone(),
            branch: worktree.branch.clone(),
            pull,
            review_fixes: 0,
            ci_fixes: record.retry_count,
            infra_reruns: 0,
            attempt: 0,
            rounds: record.review_rounds,
            summary: None,
            task: record,
        };
        loop {
            if let Some(end) = self.landed(&job).await? {
                return Ok(end);
            }
            match self.pass(&mut job).await {
                Ok(Next::Again) => continue,
                Ok(Next::Done(end)) => return Ok(end),
                Err(error) => {
                    // A merge deletes the branch, which fails a push.
                    let end = self
                        .escalate(&job, "The delivery loop stopped", &error.to_string())
                        .await?;
                    return match end {
                        Delivered::Merged(_) => Ok(end),
                        _ => Err(error),
                    };
                }
            }
        }
    }

    /// The end of a run whose request was merged while it was working on it.
    async fn landed(&self, job: &Job) -> Result<Option<Delivered>, OrchestratorError> {
        let Some(pull) = &job.pull else {
            return Ok(None);
        };
        let task = self.repo.get::<TaskRecord>(&job.task.id).await;
        if !task
            .map_err(storage)?
            .is_some_and(|t| t.status == TaskStatus::Merged)
        {
            return Ok(None);
        }
        self.note("delivery.merged", job, json!({ "pr": pull.number }))
            .await?;
        Ok(Some(Delivered::Merged(pull.id.clone())))
    }

    /// One pass: checks, push, review, CI.
    async fn pass(&self, job: &mut Job) -> Result<Next, OrchestratorError> {
        job.attempt += 1;
        let run_report = {
            let (checks, worktree, attempt) =
                (self.checks.clone(), job.worktree.clone(), job.attempt);
            tokio::task::spawn_blocking(move || checks.run_detailed(&worktree, attempt))
                .await
                .map_err(joined)?
        };
        if let Some(ref warning) = run_report.warning {
            self.card(
                job,
                MessageKind::StatusNote,
                json!({
                    "reason": "checks_unsandboxed",
                    "sandbox": run_report.sandbox,
                    "text": warning,
                }),
            )
            .await?;
        }
        let mut audit = json!({
            "sandboxed": run_report.sandboxed,
            "sandbox": run_report.sandbox,
            "network": run_report.network,
        });
        if let Some(ref warning) = run_report.warning {
            audit["warning"] = json!(warning);
        }
        match run_report.report {
            ChecksReport::Passed { summary } => {
                audit["passed"] = json!(true);
                audit["summary"] = json!(summary);
                self.note("delivery.checks", job, audit).await?;
            }
            ChecksReport::Failed { summary } => {
                audit["passed"] = json!(false);
                self.note("delivery.checks", job, audit).await?;
                return self
                    .fix_checks(
                        job,
                        "The host's confirmed checks fail",
                        format!("The host's confirmed checks fail on your work. Fix them, then commit.\n{summary}"),
                        summary.clone(),
                    )
                    .await;
            }
            ChecksReport::Unusable { reason } => {
                audit["passed"] = json!(false);
                audit["unusable"] = json!(true);
                self.note("delivery.checks", job, audit).await?;
                return self
                    .escalate(job, "The confirmed checks cannot run", &reason)
                    .await
                    .map(Next::Done);
            }
        }

        let Some(head) = self.push(job).await? else {
            return self
                .escalate(
                    job,
                    "The coder changed nothing",
                    "There is no commit to open a pull request for.",
                )
                .await
                .map(Next::Done);
        };

        if let Some(next) = self.review(job, &head).await? {
            return Ok(next);
        }
        self.ci(job, &head).await
    }

    /// Commits and pushes the worktree, and opens the request on the first push.
    /// `None` when the branch holds nothing beyond the base.
    async fn push(&self, job: &mut Job) -> Result<Option<String>, OrchestratorError> {
        let message = commit_message(&job.task);
        let (worktree, base) = (job.worktree.clone(), self.config.base_branch.clone());
        let head = self
            .git(move |git| {
                git.checkpoint(&worktree, &message)?;
                if !git.is_ahead(&worktree, &base)? {
                    return Ok(None);
                }
                git.head(&worktree).map(Some)
            })
            .await?;
        let Some(head) = head else {
            return Ok(None);
        };
        let (worktree, branch) = (job.worktree.clone(), job.branch.clone());
        self.audited
            .call(
                "push_branch",
                &job.task.id,
                json!({ "branch": job.branch, "head_sha": head }),
                move |forge| forge.push_branch(&worktree, &branch),
            )
            .await
            .map_err(forge_error)?;
        match &job.pull {
            None => self.open(job, &head).await?,
            Some(pull) => {
                let head = head.clone();
                self.repo
                    .update::<PullRequestRecord>(&pull.id, |p| {
                        p.head_sha = head;
                        p.review_status = PENDING.into();
                        p.ci_status = PENDING.into();
                    })
                    .await
                    .map_err(storage)?;
            }
        }
        Ok(Some(head))
    }

    async fn open(&self, job: &mut Job, head: &str) -> Result<(), OrchestratorError> {
        let request = CreatePrRequest {
            head: job.branch.clone(),
            base: self.config.base_branch.clone(),
            title: format!("{}: {}", job.task.code, job.task.title),
            body: format!(
                "Task {} of {}.\n\n{}\n\nOpened by the Foundry. It is merged only when you run /merge.",
                job.task.id,
                job.task.sprint.as_deref().unwrap_or("no sprint"),
                job.summary.as_deref().unwrap_or("")
            ),
            draft: false,
        };
        let info = self
            .audited
            .call(
                "create_pr",
                &job.task.id,
                json!({ "branch": job.branch, "base": self.config.base_branch, "head_sha": head }),
                move |forge| forge.create_pr(&request),
            )
            .await
            .map_err(forge_error)?;
        let provider = self.forge.provider();
        let id = pull_request_id(provider, info.number, self.git.repo());
        self.repo
            .put(PullRequestRecord {
                id: id.clone(),
                task: Some(job.task.id.clone()),
                provider: match provider {
                    ForgeProvider::GitHub => VcsProvider::Github,
                    ForgeProvider::GitLab => VcsProvider::Gitlab,
                },
                pr_number: info.number,
                url: info.url.clone(),
                head_branch: job.branch.clone(),
                head_sha: head.to_string(),
                ci_status: PENDING.into(),
                review_status: PENDING.into(),
                staging_status: PENDING.into(),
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
            })
            .await
            .map_err(storage)?;
        self.set_status(&job.task.id, TaskStatus::PrOpen).await?;
        job.pull = Some(Pull {
            number: info.number,
            id,
            url: info.url,
        });
        Ok(())
    }

    /// Reviews `head`. `None` when it passed; otherwise how the loop goes on.
    async fn review(&self, job: &mut Job, head: &str) -> Result<Option<Next>, OrchestratorError> {
        let pull = job
            .pull
            .as_ref()
            .ok_or(OrchestratorError::PreconditionFailed("no request"))?;
        let (number, pull_id) = (pull.number, pull.id.clone());
        self.set_status(&job.task.id, TaskStatus::InReview).await?;
        let review_head = head.to_string();
        let checkout = self
            .git(move |git| git.review(number, &review_head))
            .await?;
        let brief = format!(
            "Review pull request #{number} ({} into {}) at commit {head}. The checkout is that \
             commit; compare it with {} (`git diff {}...HEAD`). Report every problem as a finding \
             with its file and line, and mark the ones that must be fixed before merging as blocking.",
            job.branch, self.config.base_branch, self.config.base_branch, self.config.base_branch
        );
        let ran = self
            .run_agent(job, SlotRole::Reviewer, checkout.clone(), brief)
            .await;
        let path = checkout.clone();
        if let Err(error) = self.git(move |git| git.remove(&path)).await {
            let _ = self
                .note(
                    "delivery.review_cleanup_failed",
                    job,
                    json!({
                        "pr": number,
                        "path": checkout.display().to_string(),
                        "error": error.to_string(),
                    }),
                )
                .await;
        }
        let (reviewer, outcome) = match ran? {
            Ok(ran) => ran,
            Err(why) => {
                return self
                    .escalate(job, "The review could not run", &why)
                    .await
                    .map(|end| Some(Next::Done(end)));
            }
        };
        let Some((approved, findings)) = outcome
            .review
            .filter(|_| outcome.status == RunStatus::Success)
        else {
            return self
                .escalate(
                    job,
                    "The reviewer gave no verdict",
                    outcome
                        .failure
                        .as_deref()
                        .unwrap_or("The review run ended without one."),
                )
                .await
                .map(|end| Some(Next::Done(end)));
        };

        let now_at = self
            .forge_read(move |forge| forge.merge_state(number))
            .await?
            .head_sha;
        if now_at != head {
            self.note(
                "delivery.review_stale",
                job,
                json!({ "pr": number, "reviewed": head, "now": now_at }),
            )
            .await?;
            return self
                .escalate(
                    job,
                    "The pull request changed while it was reviewed",
                    &format!("It was reviewed at {head} but its branch is now at {now_at}, which the Foundry did not push."),
                )
                .await
                .map(|end| Some(Next::Done(end)));
        }

        let blocking: Vec<&Finding> = findings.iter().filter(|f| f.blocking).collect();
        let passed = approved && blocking.is_empty();
        let to_fix: Vec<&Finding> = if passed || !blocking.is_empty() {
            blocking
        } else {
            findings.iter().collect()
        };
        job.rounds += 1;
        let round = job.rounds;
        let verdict = if passed {
            ReviewVerdict::Pass
        } else {
            ReviewVerdict::ChangesRequested
        };
        let listing = findings_text(&to_fix);
        let reviewed = head.to_string();
        let recorded = self
            .repo
            .update::<PullRequestRecord>(&pull_id, |p| {
                if p.head_sha == reviewed {
                    p.review_rounds += 1;
                    p.open_review_issues = Some(to_fix.len() as u32);
                    p.review_status = if passed {
                        "APPROVED"
                    } else {
                        "CHANGES_REQUESTED"
                    }
                    .into();
                }
            })
            .await
            .map_err(storage)?;
        if recorded.is_none_or(|p| p.head_sha != head) {
            return Err(OrchestratorError::NotReady(
                "the request moved while its review was recorded".into(),
            ));
        }
        self.repo
            .put(ReviewCycleRecord {
                id: format!("review-{}", uuid::Uuid::new_v4().simple()),
                task: job.task.id.clone(),
                pull_request: pull_id.clone(),
                head_sha: head.to_string(),
                round,
                verdict,
                blocking_issues: to_fix.len() as u32,
                summary: outcome.summary.clone(),
                reviewer_slot: Some(reviewer),
                at: self.repo.now(),
            })
            .await
            .map_err(storage)?;
        self.repo
            .update::<TaskRecord>(&job.task.id, |t| t.review_rounds = round)
            .await
            .map_err(storage)?;
        if passed {
            return Ok(None);
        }
        if to_fix.is_empty() {
            return self
                .escalate(
                    job,
                    "The reviewer did not approve but listed nothing to fix",
                    "",
                )
                .await
                .map(|end| Some(Next::Done(end)));
        }
        if job.review_fixes >= self.config.review_cycle_cap {
            return self
                .escalate(
                    job,
                    &format!(
                        "The review still asks for changes after {} fix(es)",
                        job.review_fixes
                    ),
                    &listing,
                )
                .await
                .map(|end| Some(Next::Done(end)));
        }
        job.review_fixes += 1;
        let payload = ReviewPayload {
            verdict: Posted::RequestChanges,
            body: listing.clone(),
        };
        self.audited
            .call(
                "post_review",
                &pull_id,
                json!({ "pr": number, "head_sha": head, "findings": to_fix.len() }),
                move |forge| forge.post_review(number, &payload),
            )
            .await
            .map_err(forge_error)?;
        let brief = format!(
            "The review of pull request #{number} at {head} asks for changes. Fix every finding, then commit.\n{listing}"
        );
        self.fix(job, brief).await.map(Some)
    }

    /// Waits for CI on the reviewed `head`.
    async fn ci(&self, job: &mut Job, head: &str) -> Result<Next, OrchestratorError> {
        let pull_id = job.pull.as_ref().map(|p| p.id.clone()).unwrap_or_default();
        self.set_status(&job.task.id, TaskStatus::WaitingCi).await?;
        let started = Instant::now();
        loop {
            let at = head.to_string();
            let summary = self.forge_read(move |forge| forge.poll_ci(&at)).await?;
            let label = ci_label(summary.status);
            self.repo
                .update::<PullRequestRecord>(&pull_id, |p| p.ci_status = label.into())
                .await
                .map_err(storage)?;
            if let Some(end) = self.landed(job).await? {
                return Ok(Next::Done(end));
            }
            match summary.status {
                CiStatus::Passed => return self.ready(job, head).await.map(Next::Done),
                CiStatus::Failed
                    if summary.failure == Some(CiFailureKind::RunnerInfra)
                        && job.infra_reruns == 0 =>
                {
                    job.infra_reruns += 1;
                    let at = head.to_string();
                    self.audited
                        .call(
                            "rerun_failed_ci",
                            &pull_id,
                            json!({ "head_sha": head }),
                            move |forge| forge.rerun_failed_ci(&at),
                        )
                        .await
                        .map_err(forge_error)?;
                }
                CiStatus::Failed => {
                    let at = head.to_string();
                    let log = self
                        .forge_read(move |forge| forge.fetch_failed_ci_logs(&at))
                        .await?;
                    return self
                        .fix_checks(
                            job,
                            "CI fails",
                            format!("CI failed on {head}. Fix the failure, then commit. The failed jobs' log ends:\n{log}"),
                            log.clone(),
                        )
                        .await;
                }
                CiStatus::Canceled | CiStatus::Manual => {
                    return self
                        .escalate(
                            job,
                            "CI needs you",
                            &format!("CI on {head} is {}.", label.to_lowercase()),
                        )
                        .await
                        .map(Next::Done);
                }
                CiStatus::Pending | CiStatus::Running => {}
            }
            if started.elapsed() >= self.config.ci_timeout {
                return self
                    .escalate(
                        job,
                        "CI did not finish",
                        &format!(
                            "CI on {head} was still {} when the wait ran out.",
                            label.to_lowercase()
                        ),
                    )
                    .await
                    .map(Next::Done);
            }
            tokio::time::sleep(self.config.ci_poll).await;
        }
    }

    /// A failed check or CI run: the coder fixes it, unless the fixes are used up.
    async fn fix_checks(
        &self,
        job: &mut Job,
        what: &str,
        brief: String,
        detail: String,
    ) -> Result<Next, OrchestratorError> {
        if job.ci_fixes >= self.config.ci_fix_cap {
            return self
                .escalate(
                    job,
                    &format!("{what} after {} fix(es)", job.ci_fixes),
                    &detail,
                )
                .await
                .map(Next::Done);
        }
        job.ci_fixes += 1;
        let fixes = job.ci_fixes;
        self.repo
            .update::<TaskRecord>(&job.task.id, |t| t.retry_count = fixes)
            .await
            .map_err(storage)?;
        self.fix(job, brief).await
    }

    async fn fix(&self, job: &mut Job, brief: String) -> Result<Next, OrchestratorError> {
        if let Some(end) = self.landed(job).await? {
            return Ok(Next::Done(end));
        }
        self.set_status(&job.task.id, TaskStatus::Remediating)
            .await?;
        let worktree = job.worktree.clone();
        let ran = self
            .run_agent(job, SlotRole::Coder, worktree, brief)
            .await?;
        // Merged while the coder worked: whatever it says, there is nothing to do.
        if let Some(end) = self.landed(job).await? {
            return Ok(Next::Done(end));
        }
        match ran {
            Ok((_, outcome)) if outcome.question.is_some() => {
                let question = outcome.question.unwrap_or_default();
                let answered = match &self.kb {
                    Some(kb) => matches!(kb.settle(&question).await, Ok(Settled::Answered { .. })),
                    None => false,
                };
                self.note(
                    "delivery.asked",
                    job,
                    json!({ "question": question, "kb_answered": answered }),
                )
                .await?;
                Ok(Next::Done(Delivered::Asked(question)))
            }
            Ok((_, outcome)) if outcome.status == RunStatus::Success => {
                job.summary = outcome.summary.or(job.summary.take());
                Ok(Next::Again)
            }
            Ok((_, outcome)) => self
                .escalate(
                    job,
                    "The coder's fix did not finish",
                    outcome.failure.as_deref().unwrap_or("The run failed."),
                )
                .await
                .map(Next::Done),
            Err(why) => self
                .escalate(job, "No coder could take the fix", &why)
                .await
                .map(Next::Done),
        }
    }

    async fn ready(&self, job: &Job, head: &str) -> Result<Delivered, OrchestratorError> {
        let pull = job
            .pull
            .as_ref()
            .ok_or(OrchestratorError::PreconditionFailed("no request"))?;
        self.set_status(&job.task.id, TaskStatus::MergeReady)
            .await?;
        self.note(
            "delivery.merge_ready",
            job,
            json!({ "pr": pull.number, "head_sha": head }),
        )
        .await?;
        let short = &head[..head.len().min(12)];
        let automatic = match &self.factory_dir {
            Some(dir) => auto_merge::is_on(&self.repo, dir).await,
            None => false,
        };
        let then = if automatic {
            "Auto-merge is on, so the Foundry merges it next.".to_string()
        } else {
            format!("Nothing is merged until you run /merge {}.", pull.number)
        };
        let text = format!(
            "Ready to merge: {} {} (#{}, {}). The review approved {short} and its CI is green. \
             {then}",
            job.task.code, job.task.title, pull.number, pull.url
        );
        self.card(
            job,
            MessageKind::PrReady,
            json!({
                "reason": "ready_to_merge",
                "pr": pull.id,
                "number": pull.number,
                "url": pull.url,
                "head_sha": head,
                "text": text,
            }),
        )
        .await?;
        Ok(Delivered::MergeReady(pull.id.clone()))
    }

    /// Blocks the task on an `ESCALATED` question, and frees every slot it held.
    async fn escalate(
        &self,
        job: &Job,
        reason: &str,
        detail: &str,
    ) -> Result<Delivered, OrchestratorError> {
        // Nothing is left to ask about a merged request.
        if let Some(end) = self.landed(job).await? {
            return Ok(end);
        }
        let id = ask_the_user(&self.repo, &job.task, system(), reason, detail).await?;
        self.note(
            "delivery.escalated",
            job,
            json!({ "reason": reason, "question": id }),
        )
        .await?;
        Ok(Delivered::Escalated(id))
    }

    /// Runs an agent with `role` on the task, in `worktree`, once one is free.
    /// `Err` (inside) when it could not run.
    async fn run_agent(
        &self,
        job: &Job,
        role: SlotRole,
        worktree: PathBuf,
        brief: String,
    ) -> Result<Result<(u32, RunOutcome), String>, OrchestratorError> {
        let task = job.task.id.clone();
        let slot = loop {
            if let Some(slot) = claim_slot(&self.repo, &task, role).await? {
                break slot;
            }
            tokio::time::sleep(self.config.tick).await;
        };
        let answers = if role == SlotRole::Coder {
            answers_for(&self.repo, &task).await?
        } else {
            Vec::new()
        };
        let spec = WorkerSpec {
            slot,
            task: task.clone(),
            worktree,
            read_only: role == SlotRole::Reviewer,
            answers,
            brief: Some(brief),
            review_base: (role == SlotRole::Reviewer).then(|| self.config.base_branch.clone()),
        };
        match self.workers.run_worker(spec).await {
            Ok(outcome) => Ok(Ok((slot, outcome))),
            Err(error) => {
                release_slot(&self.repo, slot, &task).await?;
                Ok(Err(error.to_string()))
            }
        }
    }

    async fn set_status(&self, task: &str, status: TaskStatus) -> Result<(), OrchestratorError> {
        self.repo
            .update::<TaskRecord>(task, |t| t.move_to(status))
            .await
            .map_err(storage)?;
        Ok(())
    }

    async fn note(
        &self,
        action: &str,
        job: &Job,
        mut details: Value,
    ) -> Result<(), OrchestratorError> {
        if let Some(pull) = &job.pull {
            details["pull_request"] = json!(pull.id);
        }
        self.repo
            .audit(system(), action, &job.task.id, details)
            .await
            .map_err(storage)
    }

    async fn card(
        &self,
        job: &Job,
        kind: MessageKind,
        payload: Value,
    ) -> Result<(), OrchestratorError> {
        self.repo
            .send_message(AgentMessageRecord {
                id: String::new(),
                from_slot: None,
                to_slot: ORCHESTRATOR_SLOT,
                sprint: job.task.sprint.clone(),
                task: Some(job.task.id.clone()),
                kind,
                payload,
                status: MessageStatus::Unread,
                created_at: self.repo.now(),
            })
            .await
            .map_err(storage)?;
        Ok(())
    }

    async fn git<T: Send + 'static>(
        &self,
        op: impl FnOnce(&GitManager<G>) -> Result<T, OrchestratorError> + Send + 'static,
    ) -> Result<T, OrchestratorError> {
        let git = self.git.clone();
        tokio::task::spawn_blocking(move || op(&git))
            .await
            .map_err(joined)?
    }

    /// A forge read, which changes nothing and is not audited.
    async fn forge_read<T: Send + 'static>(
        &self,
        op: impl FnOnce(&F) -> Result<T, ForgeError> + Send + 'static,
    ) -> Result<T, OrchestratorError> {
        let forge = self.forge.clone();
        tokio::task::spawn_blocking(move || op(&forge))
            .await
            .map_err(joined)?
            .map_err(forge_error)
    }
}

impl<D: FoundryDb, R: AgentRunner + 'static, F: ForgeClient, G: GitRunner + 'static> TaskDelivery
    for Delivery<D, R, F, G>
{
    fn deliver<'a>(
        &'a self,
        task: &'a str,
        _slot: u32,
        worktree: &'a Worktree,
    ) -> DeliveryFuture<'a> {
        Box::pin(async move {
            match self.deliver_task(task, worktree).await {
                Ok(Delivered::MergeReady(pr)) => Ok(format!("{pr} is ready to merge")),
                Ok(Delivered::Merged(pr)) => Ok(format!("{pr} was merged")),
                Ok(Delivered::Escalated(question) | Delivered::Asked(question)) => {
                    Ok(format!("waiting for the answer to {question}"))
                }
                Err(error) => Err(error.to_string()),
            }
        })
    }
}

fn ci_label(status: CiStatus) -> &'static str {
    match status {
        CiStatus::Passed => "PASSED",
        CiStatus::Failed => "FAILED",
        CiStatus::Running => "RUNNING",
        CiStatus::Manual => "MANUAL",
        CiStatus::Canceled => "CANCELED",
        CiStatus::Pending => PENDING,
    }
}

/// One short line: the task's code and title, without control characters.
fn commit_message(task: &TaskRecord) -> String {
    let line: String = format!("foundry: {} {}", task.code, task.title)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(120)
        .collect();
    line.trim().to_string()
}

fn findings_text(findings: &[&Finding]) -> String {
    findings
        .iter()
        .map(|f| {
            let at = match f.line {
                Some(line) => format!("{}:{line}", f.file),
                None => f.file.clone(),
            };
            let severity = format!("{:?}", f.severity).to_lowercase();
            format!("- {at} ({severity}): {}", f.comment)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
