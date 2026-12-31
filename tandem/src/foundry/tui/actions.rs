//! What the user's commands and answers do. Each runs off the render path and
//! reports back in the chat.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::activity_panel::{AgentActivity, MAX_HOST_ROWS};
use crate::factory::approval::{AGENT_ENV_VARS, Caller, require_user};
use crate::factory::broker::git::{AllowedGitSubcommand, run_git};
use crate::factory::commands::lookup_tmux_pane_role;
use crate::foundry::config::{FactoryConfig, Seed};
use crate::foundry::forge::gh::GhCli;
use crate::foundry::forge::glab::GlabCli;
use crate::foundry::git::GitManager;
use crate::foundry::git::worktrees::{SystemGit, WorktreeManager};
use crate::foundry::orchestrator::auto_merge::{self, Checkout};
use crate::foundry::orchestrator::build_gate::{BuildGate, BuildStep, SprintTool};
use crate::foundry::orchestrator::cancel;
use crate::foundry::orchestrator::intake::{Assessment, Choice, IdeaIntake, label};
use crate::foundry::orchestrator::merge::{self, MergeProbe, NextStep, Readiness, Reason};
use crate::foundry::orchestrator::plan_review::{Lint, PlanResult, PlanReview, ReviewError};
use crate::foundry::orchestrator::planner::{Planner, PlannerConfig};
use crate::foundry::orchestrator::pr_status::{PrStatus, tool_actions};
use crate::foundry::orchestrator::preempt::{PreemptConfig, Preemptor, WorkerControl};
use crate::foundry::orchestrator::scheduler::TaskScheduler;
use crate::foundry::orchestrator::state_machine::{OrchestratorError, TransitionCommand};
use crate::foundry::orchestrator::vcs_poller::repository_of;
use crate::foundry::orchestrator::{Orchestrator, TransitionRequest};
use crate::foundry::runner::agy::AgyPermissions;
use crate::foundry::runner::antigravity_status::{AntigravityStatus, antigravity_status};
use crate::foundry::runner::env::SignIn;
use crate::foundry::runner::gemini_key::GeminiKey;
use crate::foundry::runner::installed::InstalledRunner;
use crate::foundry::runner::provider::{Antigravity, KEY_CHANGED};
use crate::foundry::runner::session::{RunnerConfig, WorkerRunner};
use crate::foundry::runner::settings::Confirmation;
use crate::foundry::runner::{AgentRunner, STARTED};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::bootstrap::factory_root;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::tui::inspect_overlay::{read_end, read_tail};
use crate::prs::gated_merge::{self, ForceMergeAck, MergeError, MergeGateEvidence, MergeTarget};
use crate::prs::{CliRunner, VcsProvider as ItemProvider, remote, repos};

const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_LISTED: usize = 10;
const NEW_COMMIT: &str = "it has a new commit since it was checked.";
const SETTLE: std::time::Duration = std::time::Duration::from_secs(2);
const SETTLE_TRIES: u32 = 4;
const DELIVERY: &str = "The Foundry opens a pull request for each task and fixes what its review \
     and CI find; each merge waits for your /merge.";

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Answer {
        question: String,
        answer: String,
    },
    Idea(String),
    /// The user's pick on a feasibility card.
    Choose {
        idea: String,
        option: String,
    },
    /// Free text typed while a feasibility card waits.
    IdeaNote {
        idea: String,
        note: String,
    },
    Retry(String),
    /// `/revise <note>`: send the plan under review back to the planner.
    Revise(String),
    /// `/reject`: drop the plan under review.
    Reject,
    Plan(Option<String>),
    Build(Option<String>),
    Hotfix(String),
    /// `/merge` (or `/force-merge`, `force`): check the request live.
    CheckMerge {
        pr_id: String,
        force: bool,
    },
    /// Enter on a ready request: merge it at the checked commit.
    Merge {
        pr_id: String,
        evidence: MergeGateEvidence,
    },
    /// [APPROVE]: the user's review of the commit on a request now.
    Approve {
        pr_id: String,
        /// The commit the screen showed, or the one the dialog named.
        head_sha: String,
        /// The open findings the dialog named, once the user confirmed it.
        confirmed: Option<u32>,
    },
    /// [MERGE]: check a request and merge it, as Enter on a ready `/merge` does.
    MergeNow {
        pr_id: String,
    },
    /// Every open request of a merge set, in order.
    MergeSet {
        group: String,
    },
    /// A step chosen for a request that is not ready, other than the risk step.
    MergeStep {
        pr_id: String,
        step: NextStep,
    },
    ForceMerge {
        pr_id: String,
        evidence: MergeGateEvidence,
        ack: ForceMergeAck,
    },
    Wake(String),
    Dismiss(String),
    /// `/abort`, confirmed: drop the plan, or pause the sprint.
    Abort,
    /// `/cancel-sprint`: first asks what it would do, then does it.
    CancelSprint {
        confirmed: bool,
    },
    Inspect {
        slot: u32,
    },
    /// `/settings`: show the current settings.
    OpenSettings,
    SetSetting {
        key: String,
        value: String,
    },
    /// The user typed CONFIRM for a setting that needs it.
    Confirm(Confirmation),
    SaveGeminiKey(GeminiKey),
    RemoveGeminiKey,
    /// How the next run of a Gemini role starts, asked while the settings are open.
    AntigravityStatus,
    /// Enter on the Antigravity row: install what is missing.
    InstallAntigravity,
    /// The Activity panel is open: what are the agents and the host doing?
    Activity,
}

/// Which of the chosen settings may take effect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Confirmed {
    pub sign_in: bool,
    pub agy_permissions: bool,
    pub auto_merge: bool,
}

#[derive(Debug)]
pub enum Reply {
    Settings {
        config: Box<FactoryConfig>,
        confirmed: Confirmed,
    },
    Antigravity(AntigravityStatus),
    Said(String),
    Failed(String),
    ConfirmForceMerge {
        pr_id: String,
        evidence: MergeGateEvidence,
    },
    /// The reviewer has findings open on the commit the user asked to approve.
    /// What the loop that merges has to say: new reasons it left a request, and
    /// whether auto-merge waits for the user's confirmation.
    AutoMerge {
        unconfirmed: bool,
        held: Vec<String>,
    },
    /// What `/cancel-sprint` would stop and keep, for the user to confirm.
    ConfirmCancel {
        sprint: String,
        lines: Vec<String>,
    },
    ConfirmApproval {
        /// Why it asks, for the dialog.
        lines: Vec<String>,
        pr_id: String,
        label: String,
        head_sha: String,
        findings: u32,
    },
    MergeChecked {
        pr_id: String,
        readiness: Readiness,
        force: bool,
        note: Option<String>,
    },
    MergeCheckFailed {
        pr_id: String,
        error: String,
    },
    Log {
        slot: u32,
        lines: Vec<String>,
    },
    PrStatuses(BTreeMap<String, PrStatus>),
    Activity {
        agents: Vec<AgentActivity>,
        host: Vec<String>,
    },
}

pub type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// The agent role of a tmux pane, if it has one.
pub type PaneRoles = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type MergeRunners = Arc<dyn Fn(ItemProvider) -> CliRunner + Send + Sync>;
/// The forge of a repository, for `/merge`'s live check and its next steps.
pub type Probes = Arc<dyn Fn(&Path, ItemProvider) -> Option<Arc<dyn MergeProbe>> + Send + Sync>;

fn system_probe(path: &Path, provider: ItemProvider) -> Option<Arc<dyn MergeProbe>> {
    let origin = remote::origin(path)?;
    let remote = remote::Remote {
        provider,
        host: origin.host,
    };
    Some(match provider {
        ItemProvider::GitHub => Arc::new(GhCli::system(path.to_path_buf(), remote)),
        ItemProvider::GitLab => Arc::new(GlabCli::system(path.to_path_buf(), remote)),
    })
}

/// The pushes, requests, comments and merges the Activity panel lists.
const HOST_ACTIONS: [&str; 11] = [
    "forge.push_branch",
    "forge.create_pr",
    "forge.post_review",
    "forge.rerun_failed_ci",
    "merge.user_executed",
    "merge.force_executed",
    "merge.auto_executed",
    "merge.completed",
    "merge.failed",
    "merge.sent_back",
    "merge.rerun_ci",
];
/// How long a finished run stays in the Activity panel.
const RECENT_RUN: Duration = Duration::from_secs(300);

struct RunTail {
    seconds: u64,
    /// How long since the log was last written.
    quiet: Duration,
    actions: Vec<String>,
}

/// The latest tool calls in the most recently written of `logs`.
async fn newest_run(folder: PathBuf, logs: Vec<PathBuf>) -> Result<Option<RunTail>, String> {
    tokio::task::spawn_blocking(move || {
        let (written, path) = logs
            .into_iter()
            .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
            .max()?;
        let seconds = std::fs::metadata(&path)
            .and_then(|m| m.created())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .map_or(0, |d| d.as_secs());
        let lines: Vec<String> = read_end(&folder, &path)
            .map(|(end, _)| end.lines().map(str::to_string).collect())
            .unwrap_or_default();
        Some(RunTail {
            seconds,
            quiet: written.elapsed().unwrap_or_default(),
            actions: tool_actions(&lines),
        })
    })
    .await
    .map_err(text)
}

/// Why [MERGE] merged nothing. It never offers a way past what holds it back.
fn held_back(label: &str, reasons: &[Reason], url: Option<&str>) -> String {
    let why: Vec<String> = reasons.iter().map(Reason::text).collect();
    let mut said = format!("{label} can't be merged yet. {}", why.join(" "));
    if reasons.iter().any(|r| {
        matches!(
            r,
            Reason::ReviewMissing | Reason::ReviewOutdated | Reason::ReviewChanges(_)
        )
    }) {
        said.push_str(" [APPROVE] records your own review of this commit.");
    }
    if let Some(url) = url {
        said.push_str(&format!(" See {url}"));
    }
    said
}

fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    }
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "foundry-tui".to_string(),
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Gives the preemptor the workers of a runner this screen also uses.
struct SharedRunner<D: FoundryDb, R: AgentRunner + 'static>(Arc<WorkerRunner<D, R>>);

impl<D: FoundryDb, R: AgentRunner + 'static> WorkerControl for SharedRunner<D, R> {
    fn request_checkpoint(&self, slot: &AgentSlot, task: &str) -> Result<(), OrchestratorError> {
        self.0.request_checkpoint(slot, task)
    }

    fn interrupt(&self, slot: &AgentSlot) -> Result<(), OrchestratorError> {
        self.0.interrupt(slot)
    }

    fn is_running(&self, slot: &AgentSlot) -> bool {
        self.0.is_running(slot)
    }
}

/// The only id of `ids`, or what to type instead.
fn only(ids: Vec<String>, what: &str, command: &str) -> Result<String, String> {
    match ids.as_slice() {
        [id] => Ok(id.clone()),
        [] => Err(format!("There is no {what} yet.")),
        many => Err(format!(
            "Which {what}? {command} <id>: {}",
            many.iter()
                .take(MAX_LISTED)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn request_label(evidence: &MergeGateEvidence) -> String {
    match evidence.provider {
        ItemProvider::GitHub => format!("PR #{}", evidence.pr_number),
        ItemProvider::GitLab => format!("MR !{}", evidence.pr_number),
    }
}

pub struct Executor<D: FoundryDb, R: AgentRunner + 'static = InstalledRunner<D>> {
    repo: Repo<D>,
    workspace: PathBuf,
    orchestrator: Arc<Orchestrator<D>>,
    runner: Arc<WorkerRunner<D, R>>,
    intake: Arc<IdeaIntake<D, R>>,
    review: PlanReview<D, R>,
    gate: BuildGate<D>,
    sync: Arc<MarkdownSync<D>>,
    env: Env,
    pane_role: PaneRoles,
    merge_runners: MergeRunners,
    probes: Probes,
    ci_fix_cap: u32,
    antigravity: Option<Antigravity>,
}

impl<D: FoundryDb> Executor<D> {
    pub fn new(repo: Repo<D>, sync: Arc<MarkdownSync<D>>, workspace: PathBuf) -> Self {
        let factory_dir = factory_root(&workspace);
        let agents = InstalledRunner::discover(repo.clone(), factory_dir.clone(), SignIn::ApiKey);
        let antigravity = agents.antigravity().clone();
        antigravity.install_in_background(&factory_dir);
        Self::with_agents(repo, sync, workspace, Arc::new(agents)).with_antigravity(antigravity)
    }
}

impl<D: FoundryDb, R: AgentRunner + 'static> Executor<D, R> {
    /// An executor whose workers and planner run on `agents`.
    pub fn with_agents(
        repo: Repo<D>,
        sync: Arc<MarkdownSync<D>>,
        workspace: PathBuf,
        agents: Arc<R>,
    ) -> Self {
        let orchestrator = Arc::new(Orchestrator::new(repo.clone(), sync.clone()));
        let factory_dir = factory_root(&workspace);
        let runner = Arc::new(WorkerRunner::new(
            repo.clone(),
            sync.clone(),
            factory_dir,
            agents.clone(),
            None,
            RunnerConfig::default(),
        ));
        let planner = Arc::new(Planner::new(
            repo.clone(),
            agents,
            workspace.clone(),
            PlannerConfig::default(),
        ));
        let intake = Arc::new(IdeaIntake::new(
            repo.clone(),
            orchestrator.clone(),
            planner.clone(),
            workspace.clone(),
        ));
        let review = PlanReview::new(
            repo.clone(),
            orchestrator.clone(),
            planner,
            sync.clone(),
            workspace.clone(),
        );
        let gate = BuildGate::new(
            repo.clone(),
            orchestrator.clone(),
            sync.clone(),
            workspace.clone(),
        );
        let tmux_at = workspace.clone();
        Self {
            pane_role: Arc::new(move |pane| lookup_tmux_pane_role(&tmux_at, pane)),
            repo,
            workspace,
            orchestrator,
            runner,
            intake,
            review,
            gate,
            sync,
            env: Arc::new(|name| std::env::var(name).ok()),
            merge_runners: Arc::new(gated_merge::default_merge_runner),
            probes: Arc::new(system_probe),
            ci_fix_cap: FactoryConfig::default().ci_fix_cap,
            antigravity: None,
        }
    }

    /// What the settings show and change for Gemini roles.
    pub fn with_antigravity(mut self, antigravity: Antigravity) -> Self {
        self.antigravity = Some(antigravity);
        self
    }

    /// How plans are linted; `specs.py lint` unless a test says otherwise.
    pub fn with_lint(mut self, lint: Lint) -> Self {
        self.review = self.review.with_lint(lint);
        self
    }

    /// How `/build` changes `sprints/`; `sprints.py` unless a test says otherwise.
    pub fn with_sprint_tool(mut self, tool: SprintTool) -> Self {
        self.gate = self.gate.with_sprint_tool(tool);
        self
    }

    pub fn with_env(mut self, env: Env) -> Self {
        self.env = env;
        self
    }

    pub fn with_pane_role(mut self, pane_role: PaneRoles) -> Self {
        self.pane_role = pane_role;
        self
    }

    pub fn with_merge_runner(mut self, merge_runners: MergeRunners) -> Self {
        self.merge_runners = merge_runners;
        self
    }

    pub fn with_probes(mut self, probes: Probes) -> Self {
        self.probes = probes;
        self
    }

    /// The CI-fix cap a user's "Fix it" may go one cycle past.
    pub fn with_ci_fix_cap(mut self, cap: u32) -> Self {
        self.ci_fix_cap = cap;
        self
    }

    /// The same gate the other user-only actions use: no agent marker in the
    /// environment, and not the tmux pane of an agent.
    fn agent_refusal(&self) -> Option<String> {
        let env = |name: &str| (self.env)(name);
        let pane_role = |pane: &str| (self.pane_role)(pane);
        require_user(&Caller::tui(&env, &pane_role)).err()?;
        Some(format!(
            "This is an agent's terminal ({} or an agent's tmux pane), so nothing was changed. \
             Run tandem foundry from your own terminal.",
            AGENT_ENV_VARS.join(", ")
        ))
    }

    /// The end of the log of the worker in `slot`. Reading changes nothing, so
    /// it is not audited, and it is asked again while the log is followed.
    async fn tail(&self, slot: u32) -> Result<Vec<String>, String> {
        if let Some(refusal) = self.agent_refusal() {
            return Err(refusal);
        }
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(text)?;
        let dwarf = slots
            .into_iter()
            .find(|s| s.slot_index == slot)
            .ok_or_else(|| format!("There is no slot {slot}."))?;
        let task = dwarf.current_task.or(dwarf.last_task);
        let runs: Vec<WorkerRunRecord> = self.repo.list().await.map_err(text)?;
        let logs: Vec<PathBuf> = runs
            .into_iter()
            .filter(|run| Some(&run.task) == task.as_ref())
            .filter_map(|run| run.log_path.map(PathBuf::from))
            .collect();
        let folder = factory_root(&self.workspace).join("logs");
        tokio::task::spawn_blocking(move || {
            let newest = logs
                .into_iter()
                .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
                .max();
            match newest {
                Some((_, path)) => read_tail(&folder, &path).map_err(text),
                None => Err("Nothing has been logged for this dwarf yet.".to_string()),
            }
        })
        .await
        .map_err(text)?
    }

    /// The running agents with their latest tool calls, and the host's recent
    /// forge actions, newest first.
    async fn activity(&self) -> Result<Reply, String> {
        let mut slots: Vec<AgentSlot> = self.repo.list().await.map_err(text)?;
        slots.retain(|s| s.current_task.is_some());
        slots.sort_by_key(|s| s.slot_index);
        let runs: Vec<WorkerRunRecord> = self.repo.list().await.map_err(text)?;
        let folder = factory_root(&self.workspace).join("logs");
        let mut agents = Vec::new();
        for slot in slots {
            let task = slot.current_task.clone().unwrap_or_default();
            let logs: Vec<PathBuf> = runs
                .iter()
                .filter(|run| run.task == task && run.status == STARTED)
                .filter_map(|run| run.log_path.as_ref().map(PathBuf::from))
                .collect();
            let run = newest_run(folder.clone(), logs).await?;
            agents.push(AgentActivity {
                slot: slot.slot_index,
                role: slot.tech_role,
                task,
                seconds: run.as_ref().map_or(0, |r| r.seconds),
                actions: run.map_or_else(Vec::new, |r| r.actions),
                ended: false,
            });
        }
        for done in runs.iter().filter(|run| run.status != STARTED) {
            if agents.iter().any(|a| a.task == done.task) {
                continue;
            }
            // Old logs are not opened: only their age is looked at.
            let logs = done
                .log_path
                .iter()
                .map(PathBuf::from)
                .filter(|path| {
                    std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .is_ok_and(|at| at.elapsed().unwrap_or_default() < RECENT_RUN)
                })
                .collect();
            if let Some(run) = newest_run(folder.clone(), logs).await? {
                agents.push(AgentActivity {
                    slot: 0,
                    role: String::new(),
                    task: done.task.clone(),
                    seconds: run.seconds.saturating_sub(run.quiet.as_secs()),
                    actions: run.actions,
                    ended: true,
                });
            }
        }
        let mut rows: Vec<AuditRecord> = self.repo.list().await.map_err(text)?;
        rows.retain(|a| HOST_ACTIONS.contains(&a.action.as_str()));
        rows.sort_by(|a, b| b.at.total_cmp(&a.at));
        let host = rows
            .into_iter()
            .take(MAX_HOST_ROWS)
            .map(|row| format!("{}  {}", row.action, row.subject))
            .collect();
        Ok(Reply::Activity { agents, host })
    }

    pub async fn execute(&self, action: Action) -> Vec<Reply> {
        if action == Action::Activity {
            return vec![self.activity().await.unwrap_or_else(Reply::Failed)];
        }
        if let Action::Inspect { slot } = action {
            let lines = self.tail(slot).await.unwrap_or_else(|why| vec![why]);
            return vec![Reply::Log { slot, lines }];
        }
        if let Some(refusal) = self.agent_refusal() {
            self.record_refused(&action).await;
            return vec![Reply::Failed(refusal)];
        }
        match self.run(action).await {
            Ok(reply) => vec![reply],
            Err(error) => vec![Reply::Failed(error)],
        }
    }

    /// Refuses, and records, a change the dashboard would write itself when the
    /// terminal is an agent's. `what` is the setting or record it would change.
    pub(crate) async fn refuse_change(&self, what: &str) -> Option<String> {
        let refusal = self.agent_refusal()?;
        self.record_refused(&Action::SetSetting {
            key: what.to_string(),
            value: String::new(),
        })
        .await;
        Some(refusal)
    }

    /// Keeps note of a setting or a merge an agent's terminal asked for.
    async fn record_refused(&self, action: &Action) {
        const SETTING: &str = "settings.refused";
        const MERGE: &str = "foundry.pr.merge_denied";
        let (denied, subject) = match action {
            Action::SetSetting { key, .. } => (SETTING, key.chars().take(64).collect()),
            Action::Confirm(confirmation) => (SETTING, confirmation.setting().to_string()),
            Action::SaveGeminiKey(_) | Action::RemoveGeminiKey => {
                (SETTING, "gemini_key".to_string())
            }
            Action::Approve { pr_id, .. } => ("foundry.pr.approve_denied", pr_id.clone()),
            Action::Merge { pr_id, .. } | Action::MergeNow { pr_id } => (MERGE, pr_id.clone()),
            Action::MergeSet { group } => ("foundry.pr.merge_set_denied", group.clone()),
            Action::CancelSprint { .. } => ("sprint.cancel_denied", "sprint".to_string()),
            _ => return,
        };
        let agent = Actor {
            kind: ActorKind::Agent,
            id: "agent".to_string(),
        };
        let _ = self.repo.audit(agent, denied, &subject, json!({})).await;
    }

    fn config(&self) -> Result<FactoryConfig, String> {
        FactoryConfig::load(&factory_root(&self.workspace), &Seed::default()).map_err(text)
    }

    async fn settings_reply(&self) -> Result<Reply, String> {
        let config = self.config()?;
        let holds = async |setting: Confirmation| setting.holds(&self.repo).await.map_err(text);
        Ok(Reply::Settings {
            confirmed: Confirmed {
                sign_in: holds(Confirmation::SignIn(config.sign_in)).await?,
                agy_permissions: holds(Confirmation::AgyPermissions(config.agy_permissions))
                    .await?,
                auto_merge: holds(Confirmation::AutoMerge).await?,
            },
            config: Box::new(config),
        })
    }

    async fn set_setting(&self, key: &str, value: &str) -> Result<Reply, String> {
        let factory_dir = factory_root(&self.workspace);
        let withdrawn: &[Confirmation] = match (key, value) {
            ("agy_permissions", "sandboxed") => &[
                Confirmation::AgyPermissions(AgyPermissions::Auto),
                Confirmation::AgyPermissions(AgyPermissions::Skip),
            ],
            ("auto_merge", "off") => &[Confirmation::AutoMerge],
            _ => &[],
        };
        for confirmation in withdrawn {
            let id = confirmation.id();
            self.repo.delete::<AuditRecord>(&id).await.map_err(text)?;
        }
        FactoryConfig::set(&factory_dir, key, value).map_err(text)?;
        self.repo
            .audit(user(), "settings.changed", key, json!({ "value": value }))
            .await
            .map_err(text)?;
        if key.starts_with("models.")
            && let Some(antigravity) = &self.antigravity
        {
            antigravity.install_in_background(&factory_dir);
        }
        self.settings_reply().await
    }

    async fn confirm(&self, setting: Confirmation) -> Result<Reply, String> {
        if setting.needed() {
            self.repo
                .put(AuditRecord {
                    id: setting.id(),
                    at: self.repo.now(),
                    actor: user(),
                    action: format!("settings.confirm_{}", setting.setting()),
                    subject: setting.value().to_string(),
                    details: json!({}),
                })
                .await
                .map_err(text)?;
        }
        self.settings_reply().await
    }

    fn antigravity(&self) -> Result<&Antigravity, String> {
        self.antigravity
            .as_ref()
            .ok_or_else(|| "Antigravity is not set up here.".to_string())
    }

    async fn antigravity_status(&self) -> Result<Reply, String> {
        let models = self.config()?.models;
        antigravity_status(self.antigravity()?, &self.repo, &models)
            .await
            .map(Reply::Antigravity)
            .map_err(text)
    }

    /// Saves the key, or removes it. The record says only which of the two.
    async fn change_gemini_key(&self, key: Option<GeminiKey>) -> Result<Reply, String> {
        let antigravity = self.antigravity()?;
        let keys = antigravity.keys.clone();
        let done = if key.is_some() { "saved" } else { "removed" };
        tokio::task::spawn_blocking(move || match &key {
            Some(key) => keys.save(key),
            None => keys.remove(),
        })
        .await
        .map_err(text)??;
        self.repo
            .audit(user(), KEY_CHANGED, done, json!({}))
            .await
            .map_err(text)?;
        antigravity.install_in_background(&factory_root(&self.workspace));
        self.settings_reply().await
    }

    async fn install_antigravity(&self) -> Result<Reply, String> {
        self.antigravity()?
            .install_in_background(&factory_root(&self.workspace));
        self.settings_reply().await
    }

    async fn log(&self, command: &str, details: Value) -> Result<(), String> {
        self.repo
            .audit(user(), "foundry.command", command, details)
            .await
            .map_err(text)
    }

    async fn run(&self, action: Action) -> Result<Reply, String> {
        match action {
            Action::Answer { question, answer } => self.answer(&question, &answer).await,
            Action::Idea(idea) => self.idea(&idea).await,
            Action::Choose { idea, option } => self.choose(&idea, &option).await,
            Action::IdeaNote { idea, note } => self.note(&idea, &note).await,
            Action::Retry(idea) => self.retry(&idea).await,
            Action::Revise(note) => self.revise(&note).await,
            Action::Reject => self.reject().await,
            Action::Plan(spec) => self.plan(spec).await,
            Action::Build(sprint) => self.build(sprint).await,
            Action::Hotfix(description) => self.hotfix(&description).await,
            Action::CheckMerge { pr_id, force } => Ok(self.check_merge(pr_id, force, None).await),
            Action::Merge { pr_id, evidence } => self.merge(pr_id, &evidence).await,
            Action::Approve {
                pr_id,
                head_sha,
                confirmed,
            } => self.approve(pr_id, head_sha, confirmed).await,
            Action::MergeNow { pr_id } => self.merge_now(&pr_id).await.map(Reply::Said),
            Action::MergeSet { group } => self.merge_set(&group).await.map(Reply::Said),
            Action::MergeStep { pr_id, step } => self.merge_step(&pr_id, step).await,
            Action::ForceMerge {
                pr_id,
                evidence,
                ack,
            } => self.force_merge(&pr_id, &evidence, &ack).await,
            Action::Wake(dwarf) => self.wake_or_dismiss(&dwarf, true).await,
            Action::Dismiss(dwarf) => self.wake_or_dismiss(&dwarf, false).await,
            Action::Abort => self.abort().await,
            Action::CancelSprint { confirmed } => self.cancel_sprint(confirmed).await,
            Action::OpenSettings => self.settings_reply().await,
            Action::SetSetting { key, value } => self.set_setting(&key, &value).await,
            Action::Confirm(setting) => self.confirm(setting).await,
            Action::SaveGeminiKey(key) => self.change_gemini_key(Some(key)).await,
            Action::RemoveGeminiKey => self.change_gemini_key(None).await,
            Action::AntigravityStatus => self.antigravity_status().await,
            Action::InstallAntigravity => self.install_antigravity().await,
            Action::Inspect { slot } => self
                .tail(slot)
                .await
                .map(|lines| Reply::Log { slot, lines }),
            Action::Activity => self.activity().await,
        }
    }

    async fn answer(&self, question: &str, answer: &str) -> Result<Reply, String> {
        self.log("answer", json!({ "question": question, "answer": answer }))
            .await?;
        if let Some(step) = self
            .gate
            .settle(question, answer, &user())
            .await
            .map_err(text)?
        {
            return Ok(built(step));
        }
        let answered = TaskScheduler::new(self.repo.clone(), &FactoryConfig::default())
            .answer_question(question, answer, &user())
            .await
            .map_err(text)?;
        let requeued = match &answered.task {
            Some(task) => self
                .repo
                .get::<TaskRecord>(task)
                .await
                .map_err(text)?
                .is_some_and(|t| t.status == TaskStatus::Queued),
            None => false,
        };
        Ok(Reply::Said(if requeued {
            "Answer recorded. The task runs again with it.".to_string()
        } else {
            "Answer recorded.".to_string()
        }))
    }

    async fn apply(&self, command: TransitionCommand, actor: Actor) -> Result<(), String> {
        self.orchestrator
            .apply(TransitionRequest {
                command,
                actor,
                correlation_id: None,
            })
            .await
            .map(|_| ())
            .map_err(text)
    }

    async fn idea(&self, idea: &str) -> Result<Reply, String> {
        self.log("idea", json!({ "text": idea })).await?;
        let record = self.intake.submit(idea, &user()).await.map_err(text)?;
        self.assess(&label(&record.id)).await
    }

    /// Assesses every queued idea and says how each went.
    async fn assess(&self, queued: &str) -> Result<Reply, String> {
        let done = self.intake.drain().await.map_err(text)?;
        if done.is_empty() {
            return Ok(Reply::Said(format!(
                "{queued} is queued: ideas are assessed one at a time."
            )));
        }
        let (said, failed) = assessed(done);
        Ok(if failed {
            Reply::Failed(said.join("\n"))
        } else {
            Reply::Said(said.join("\n"))
        })
    }

    /// The result of a planning run, then the ideas that queued up behind it.
    async fn planned(
        &self,
        lead: String,
        result: Result<PlanResult, ReviewError>,
    ) -> Result<Reply, String> {
        let (mut lines, mut failed) = (vec![lead], false);
        match result.map_err(text)? {
            PlanResult::Ready { card, .. } => lines.extend(card),
            PlanResult::Problems { spec, problems } => {
                failed = true;
                lines.push(format!(
                    "{} is not ready for review:",
                    spec.as_deref().unwrap_or("The plan")
                ));
                lines.extend(problems.into_iter().map(|p| format!("  - {p}")));
                lines.push("/revise <note> sends it back to the planner · /reject drops it".into());
            }
            PlanResult::Failed { failure, paths } => {
                failed = true;
                lines.push(format!("The planner stopped: {failure}."));
                if !paths.is_empty() {
                    lines.push(format!(
                        "It changed files outside specs/: {}",
                        paths.join(", ")
                    ));
                }
                lines.push("/revise <note> tries again · /reject drops the plan".into());
            }
        }
        if let Ok(done) = self.intake.drain().await
            && !done.is_empty()
        {
            let (said, any_failed) = assessed(done);
            failed |= any_failed;
            lines.extend(said);
        }
        let said = lines.join("\n");
        Ok(if failed {
            Reply::Failed(said)
        } else {
            Reply::Said(said)
        })
    }

    async fn revise(&self, note: &str) -> Result<Reply, String> {
        self.log("revise", json!({ "note": note })).await?;
        let result = self.review.revise(note, &user()).await;
        self.planned("Revised by the planner:".into(), result).await
    }

    async fn reject(&self) -> Result<Reply, String> {
        self.log("reject", json!({})).await?;
        let spec = self.review.reject(&user()).await.map_err(text)?;
        Ok(Reply::Said(format!(
            "{spec} is rejected, and so is its idea. Type /idea <text> to start another."
        )))
    }
}

/// One line per assessed idea, and whether any of them failed.
fn assessed(done: Vec<Assessment>) -> (Vec<String>, bool) {
    let mut said = Vec::new();
    let mut failed = false;
    for assessment in done {
        match assessment {
            Assessment::Ready { idea } => said.push(format!(
                "{} is assessed: pick one of its options by number.",
                label(&idea)
            )),
            Assessment::Unreadable { idea, reason } => {
                failed = true;
                said.push(format!(
                        "{0}: the feasibility report could not be read ({reason}). Type /retry {0} to assess it again.",
                        label(&idea)
                    ));
            }
            Assessment::Failed { idea, failure } => {
                failed = true;
                said.push(format!(
                    "{0}: the assessment failed ({failure}). Type /retry {0} to try again.",
                    label(&idea)
                ));
            }
        }
    }
    (said, failed)
}

impl<D: FoundryDb, R: AgentRunner + 'static> Executor<D, R> {
    async fn choose(&self, idea: &str, option: &str) -> Result<Reply, String> {
        self.log("choose", json!({ "idea": idea, "option": option }))
            .await?;
        match self
            .intake
            .choose(idea, option, &user())
            .await
            .map_err(text)?
        {
            Choice::Planned { idea, spec } => {
                let lead = format!("{}: planned {spec} with \"{option}\".", label(&idea));
                let result = self.review.plan(&idea).await;
                self.planned(lead, result).await
            }
            Choice::Rejected { idea } => Ok(Reply::Said(format!("{} is rejected.", label(&idea)))),
        }
    }

    async fn note(&self, idea: &str, note: &str) -> Result<Reply, String> {
        self.intake.note(idea, note, &user()).await.map_err(text)?;
        Ok(Reply::Said(format!(
            "Noted on {}. Pick an option with its number, or type /idea <text> for a new idea.",
            label(idea)
        )))
    }

    async fn retry(&self, idea: &str) -> Result<Reply, String> {
        self.log("retry", json!({ "idea": idea })).await?;
        let record = self.intake.retry(idea, &user()).await.map_err(text)?;
        self.assess(&label(&record.id)).await
    }

    async fn plan(&self, spec: Option<String>) -> Result<Reply, String> {
        let state = self.repo.factory_state().await.map_err(text)?;
        let specs: Vec<String> = self
            .repo
            .list::<SpecRecord>()
            .await
            .map_err(text)?
            .into_iter()
            .map(|s| s.id)
            .collect();
        let spec = match spec.or_else(|| state.current_spec.clone()) {
            Some(spec) if specs.contains(&spec) => spec,
            Some(spec) => return Err(format!("There is no spec {spec}.")),
            None => only(specs, "spec", "/plan")?,
        };
        self.log("plan", json!({ "spec": spec })).await?;
        if state.status == FactoryStatus::PlanReview
            && state.current_spec.as_deref() == Some(spec.as_str())
        {
            return self.review_again(&spec).await;
        }
        let planning = state.status == FactoryStatus::Planning
            && state.current_spec.as_deref() == Some(spec.as_str());
        if !planning {
            self.apply(
                TransitionCommand::ReadyForPlanning { spec: spec.clone() },
                user(),
            )
            .await?;
        }
        let mut tasks: Vec<TaskRecord> = self.repo.list().await.map_err(text)?;
        tasks.retain(|t| t.spec.as_deref() == Some(spec.as_str()));
        if tasks.is_empty() {
            return Ok(Reply::Said(format!(
                "Planning {spec}. No planning agent is connected to this screen: \
                 write its tasks, then run /plan again."
            )));
        }
        self.apply(TransitionCommand::PlanningFinished, system())
            .await?;
        self.review.mark_reviewed(&spec).await.map_err(text)?;
        let listing: String = tasks
            .iter()
            .map(|t| format!("\n  {} {}", t.code, t.title))
            .collect();
        Ok(Reply::Said(format!(
            "Plan ready for review: {spec}, {} task(s):{listing}\n/build approves it.",
            tasks.len()
        )))
    }

    /// Records the plan's files as they are now as the reviewed version, after
    /// the user has looked at a hand edit.
    async fn review_again(&self, spec: &str) -> Result<Reply, String> {
        self.sync.sync_all().await.map_err(text)?;
        self.review.mark_reviewed(spec).await.map_err(text)?;
        let mut tasks: Vec<TaskRecord> = self.repo.list().await.map_err(text)?;
        tasks.retain(|t| t.spec.as_deref() == Some(spec));
        let listing: String = tasks
            .iter()
            .map(|t| format!("\n  {} {}", t.code, t.title))
            .collect();
        Ok(Reply::Said(format!(
            "Reviewed again: {spec}, {} task(s):{listing}\n/build approves it.",
            tasks.len()
        )))
    }

    async fn cancel_sprint(&self, confirmed: bool) -> Result<Reply, String> {
        if !confirmed {
            // Refused before the question, when it could not be done anyway.
            self.orchestrator
                .check(&TransitionCommand::CancelSprint, &user())
                .await
                .map_err(text)?;
            let summary = cancel::preview(&self.repo).await.map_err(text)?;
            return Ok(Reply::ConfirmCancel {
                lines: summary.plan(),
                sprint: summary.sprint,
            });
        }
        self.log("cancel-sprint", json!({})).await?;
        let summary = cancel::cancel_sprint(
            &self.orchestrator,
            &self.repo,
            &self.runner,
            user(),
            cancel::STOP_LIMIT,
        )
        .await
        .map_err(text)?;
        Ok(Reply::Said(summary.done()))
    }

    async fn abort(&self) -> Result<Reply, String> {
        let state = self.repo.factory_state().await.map_err(text)?;
        match state.status {
            FactoryStatus::Planning | FactoryStatus::PlanReview => {
                self.log("abort", json!({ "status": state.status })).await?;
                let spec = self.review.reject(&user()).await.map_err(text)?;
                Ok(Reply::Said(format!(
                    "Aborted: {spec} and its idea are rejected, and the Foundry is idle."
                )))
            }
            FactoryStatus::ExecutingSprint | FactoryStatus::Verifying => {
                let sprint = state.current_sprint.unwrap_or_default();
                if state.paused {
                    return Ok(Reply::Said(format!(
                        "{sprint} is already paused. /build resumes it; /cancel-sprint ends it."
                    )));
                }
                self.log("abort", json!({ "sprint": sprint })).await?;
                self.set_paused(true).await?;
                Ok(Reply::Said(format!(
                    "{sprint} is paused: running workers save their sessions and their tasks \
                     go back to the queue. /build resumes it; /cancel-sprint ends it."
                )))
            }
            _ => Ok(Reply::Said("There is nothing to abort now.".to_string())),
        }
    }

    async fn set_paused(&self, paused: bool) -> Result<(), String> {
        self.repo
            .update::<FactoryState>(FACTORY_STATE_ID, |state| state.paused = paused)
            .await
            .map_err(text)?;
        Ok(())
    }

    async fn build(&self, sprint: Option<String>) -> Result<Reply, String> {
        self.log("build", json!({ "sprint": sprint })).await?;
        let state = self.repo.factory_state().await.map_err(text)?;
        if state.paused
            && matches!(
                state.status,
                FactoryStatus::ExecutingSprint | FactoryStatus::Verifying
            )
            && (sprint.is_none() || sprint == state.current_sprint)
        {
            self.set_paused(false).await?;
            return Ok(Reply::Said(format!(
                "{} resumes.",
                state.current_sprint.unwrap_or_default()
            )));
        }
        let step = self
            .gate
            .build(sprint.as_deref(), &user())
            .await
            .map_err(text)?;
        Ok(built(step))
    }

    /// The worker runner the dashboard's commands and the supervisor share.
    pub fn workers(&self) -> Arc<WorkerRunner<D, R>> {
        self.runner.clone()
    }

    /// The repository coding and hotfix worktrees are cut from: the one linked
    /// repository, or the workspace itself when it is the only one.
    pub fn code_repository(&self) -> Result<PathBuf, String> {
        let home = self
            .workspace
            .canonicalize()
            .unwrap_or_else(|_| self.workspace.clone());
        let found = repos::discover(&self.workspace);
        let mut linked = found.iter().filter(|r| r.path != home);
        match (linked.next(), linked.next()) {
            (Some(one), None) => Ok(one.path.clone()),
            (None, _) if !found.is_empty() => Ok(home),
            (None, _) => Err("There is no git repository to work in.".to_string()),
            _ => Err("The Foundry needs a workspace with one linked repository.".to_string()),
        }
    }

    async fn hotfix(&self, description: &str) -> Result<Reply, String> {
        let code = self.code_repository()?;
        let head = run_git(
            AllowedGitSubcommand::RevParse,
            &["--abbrev-ref", "HEAD"],
            &code,
            GIT_TIMEOUT,
        )
        .map_err(text)?;
        self.log("hotfix", json!({ "description": description }))
            .await?;
        let worktrees = Arc::new(WorktreeManager::new(
            code.clone(),
            factory_root(&self.workspace),
            SystemGit,
        ));
        let checkpoints = Arc::new(GitManager::new(
            code,
            factory_root(&self.workspace),
            SystemGit,
        ));
        let started = Preemptor::new(
            self.orchestrator.clone(),
            self.repo.clone(),
            worktrees,
            SharedRunner(self.runner.clone()),
            PreemptConfig::default(),
        )
        .with_checkpoints(checkpoints)
        .trigger_hotfix(user(), description, head.trim())
        .await
        .map_err(text)?;
        Ok(Reply::Said(format!(
            "Hotfix {} opened on {} in {}. It takes every worker; the interrupted \
             sprint resumes after you merge it.",
            started.id,
            started.worktree.branch,
            started.worktree.path.display()
        )))
    }

    /// The forge of `pull`'s repository, for the badges' poller.
    pub fn probe_for(&self, pull: &PullRequestRecord) -> Option<Arc<dyn MergeProbe>> {
        let repository = repository_of(&self.workspace, &pull.id)?;
        let provider = match pull.provider {
            VcsProvider::Github => ItemProvider::GitHub,
            VcsProvider::Gitlab => ItemProvider::GitLab,
        };
        (self.probes)(Path::new(&repository.path), provider)
    }

    /// Whether auto-merge is turned on without the user's confirmation.
    pub async fn auto_merge_unconfirmed(&self) -> bool {
        auto_merge::unconfirmed(&self.repo, &factory_root(&self.workspace)).await
    }

    /// Merges a request that passed everything, when the user has turned that on.
    /// `seen` is what the last poll of the forge found. Nothing is merged from an
    /// agent's terminal. Returns why requests were left to the user.
    pub async fn auto_merge(
        &self,
        seen: &BTreeMap<String, PrStatus>,
    ) -> Result<Vec<String>, String> {
        if self.agent_refusal().is_some() {
            return Ok(Vec::new());
        }
        let checkout = |pull: &PullRequestRecord| {
            let path = repository_of(&self.workspace, &pull.id)?.path;
            let remote = remote::origin(&path)?;
            Some(Checkout {
                probe: self.probe_for(pull)?,
                runner: (self.merge_runners)(remote.provider),
                path,
                remote,
            })
        };
        auto_merge::step(&self.repo, &factory_root(&self.workspace), seen, &checkout)
            .await
            .map_err(text)
    }

    /// The forge of the repository `pr_id` belongs to.
    async fn probe(&self, pr_id: &str) -> Result<Arc<dyn MergeProbe>, String> {
        let pull: PullRequestRecord = self
            .repo
            .get(pr_id)
            .await
            .map_err(text)?
            .ok_or_else(|| format!("{pr_id} is not a request the Foundry opened."))?;
        let repository = repository_of(&self.workspace, pr_id)
            .ok_or_else(|| format!("The repository of {pr_id} is not in this workspace."))?;
        let provider = match pull.provider {
            VcsProvider::Github => ItemProvider::GitHub,
            VcsProvider::Gitlab => ItemProvider::GitLab,
        };
        (self.probes)(Path::new(&repository.path), provider)
            .ok_or_else(|| format!("{} has no origin remote.", repository.name))
    }

    async fn check_merge(&self, pr_id: String, force: bool, note: Option<String>) -> Reply {
        let checked = match self.probe(&pr_id).await {
            Ok(probe) => merge::readiness(&self.repo, probe, &pr_id)
                .await
                .map_err(text),
            Err(error) => Err(error),
        };
        match checked {
            Ok(readiness) => Reply::MergeChecked {
                pr_id,
                readiness,
                force,
                note,
            },
            Err(error) => Reply::MergeCheckFailed { pr_id, error },
        }
    }

    async fn merge(&self, pr_id: String, evidence: &MergeGateEvidence) -> Result<Reply, String> {
        if let Some(said) = self.merge_at(&pr_id, evidence).await? {
            return Ok(Reply::Said(said));
        }
        let note = format!(
            "{} has a new commit since it was checked, so nothing was merged. \
             Here is the check of the new commit.",
            request_label(evidence)
        );
        Ok(self.check_merge(pr_id, false, Some(note)).await)
    }

    /// Merges at the checked commit. `None` when the request has a newer one.
    async fn merge_at(
        &self,
        pr_id: &str,
        evidence: &MergeGateEvidence,
    ) -> Result<Option<String>, String> {
        let label = request_label(evidence);
        let repository = repository_of(&self.workspace, pr_id)
            .ok_or_else(|| format!("The repository of {label} is not in this workspace."))?;
        let origin = remote::origin(&repository.path)
            .ok_or_else(|| format!("{} has no origin remote.", repository.name))?;
        self.log(
            "merge",
            json!({ "request": pr_id, "head_sha": evidence.head_sha, "verdict": "ready" }),
        )
        .await?;
        let runner = (self.merge_runners)(evidence.provider);
        let target = MergeTarget {
            repo: Path::new(&repository.path),
            remote: &origin,
        };
        match gated_merge::execute_user_merge(
            &self.repo,
            &target,
            evidence,
            &user(),
            &*self.env,
            &runner,
        )
        .await
        {
            Ok(_) => {
                merge::record_merged(&self.repo, pr_id)
                    .await
                    .map_err(text)?;
                Ok(Some(format!("Merged {label}.")))
            }
            Err(MergeError::ShaMismatch) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn approve(
        &self,
        pr_id: String,
        head_sha: String,
        confirmed: Option<u32>,
    ) -> Result<Reply, String> {
        let probe = self.probe(&pr_id).await?;
        let seen = merge::head_review(&self.repo, probe, &pr_id)
            .await
            .map_err(text)?;
        let label = seen.label;
        let short: String = seen.head_sha.chars().take(7).collect();
        let newer = head_sha != seen.head_sha;
        match confirmed {
            Some(findings) if newer || findings != seen.open_findings => {
                return Err(format!(
                    "{label} changed since you confirmed, so nothing was approved. \
                     Press [APPROVE] again."
                ));
            }
            None if newer || seen.open_findings > 0 || !seen.reviewed => {
                let mut lines = Vec::new();
                if newer {
                    lines.push(format!("{short} is newer than the one on screen."));
                }
                if seen.open_findings > 0 {
                    lines.push(format!(
                        "The reviewer has {} open finding(s) on {short}. Your approval settles them.",
                        seen.open_findings
                    ));
                } else if !seen.reviewed {
                    lines.push(format!("Nothing has reviewed {short} yet."));
                }
                lines.push("Your approval lets the request be merged.".to_string());
                return Ok(Reply::ConfirmApproval {
                    pr_id,
                    label,
                    head_sha: seen.head_sha,
                    findings: seen.open_findings,
                    lines,
                });
            }
            _ => {}
        }
        let settled = merge::approve(&self.repo, &pr_id, &seen.head_sha, user())
            .await
            .map_err(text)?;
        let over = match settled {
            0 => String::new(),
            n => format!(" This settles {n} open finding(s) of the reviewer."),
        };
        Ok(Reply::Said(format!("Approved {label} at {short}.{over}")))
    }

    /// The evidence to merge `pull` with, or why it can't be merged now.
    async fn ready_to_merge(&self, pull: &PullRequestRecord) -> Result<MergeGateEvidence, String> {
        let label = merge::request_label(pull.provider, pull.pr_number);
        let probe = self.probe(&pull.id).await?;
        let checked = merge::readiness(&self.repo, probe, &pull.id)
            .await
            .map_err(|error| format!("{label} could not be checked: {error}"))?;
        match checked {
            Readiness::Ready { evidence } => Ok(evidence),
            Readiness::NotReady { reasons, .. } => Err(held_back(&label, &reasons, None)),
            Readiness::Blocked { reasons, url } => Err(held_back(&label, &reasons, Some(&url))),
        }
    }

    /// As `ready_to_merge`, giving the forge a moment to work a request out again
    /// after another one was merged into the same branch.
    async fn ready_once_settled(
        &self,
        pull: &PullRequestRecord,
    ) -> Result<MergeGateEvidence, String> {
        for _ in 0..SETTLE_TRIES {
            let probe = self.probe(&pull.id).await?;
            let checked = merge::readiness(&self.repo, probe, &pull.id).await;
            let unknown = matches!(
                &checked,
                Ok(Readiness::NotReady { reasons, .. })
                    if reasons == &[merge::Reason::MergeabilityUnknown]
            );
            if !unknown {
                break;
            }
            tokio::time::sleep(SETTLE).await;
        }
        self.ready_to_merge(pull).await
    }

    async fn merge_now(&self, pr_id: &str) -> Result<String, String> {
        let pull: PullRequestRecord = self
            .repo
            .get(pr_id)
            .await
            .map_err(text)?
            .ok_or_else(|| format!("{pr_id} is not a request the Foundry opened."))?;
        let evidence = self.ready_to_merge(&pull).await?;
        self.merge_at(pr_id, &evidence).await?.ok_or_else(|| {
            format!(
                "{} has a new commit since it was checked, so nothing was merged.",
                request_label(&evidence)
            )
        })
    }

    /// Checks every open request of the set before merging the first one, and each
    /// again right before its own merge.
    async fn merge_set(&self, group: &str) -> Result<String, String> {
        let mut pulls: Vec<PullRequestRecord> = self.repo.list().await.map_err(text)?;
        pulls.retain(|p| p.state == PrState::Open && p.merge_set.as_deref() == Some(group));
        pulls.sort_by_key(|p| (p.merge_order.unwrap_or(u32::MAX), p.pr_number));
        if pulls.is_empty() {
            return Err(format!("No open request is in merge set '{group}'."));
        }
        let mut ready = Vec::with_capacity(pulls.len());
        for pull in &pulls {
            let evidence = self
                .ready_to_merge(pull)
                .await
                .map_err(|why| format!("Merge set '{group}' was not merged. {why}"))?;
            ready.push((pull.id.as_str(), evidence));
        }
        let mut merged = Vec::with_capacity(ready.len());
        for (pull, (pr_id, checked)) in pulls.iter().zip(ready) {
            let label = request_label(&checked);
            // Merging the ones before it may have changed it.
            let why = match self.ready_once_settled(pull).await {
                Ok(evidence) if evidence.head_sha == checked.head_sha => {
                    match self.merge_at(pr_id, &evidence).await {
                        Ok(Some(_)) => {
                            merged.push(label);
                            continue;
                        }
                        Ok(None) => NEW_COMMIT.to_string(),
                        Err(error) => error,
                    }
                }
                Ok(_) => NEW_COMMIT.to_string(),
                Err(why) => why,
            };
            return Err(format!(
                "Merge set '{group}' stopped after [{}]. {label}: {why}",
                merged.join(", ")
            ));
        }
        Ok(format!(
            "Merge set '{group}' merged: {}.",
            merged.join(", ")
        ))
    }

    async fn merge_step(&self, pr_id: &str, step: NextStep) -> Result<Reply, String> {
        let pull: PullRequestRecord = self
            .repo
            .get(pr_id)
            .await
            .map_err(text)?
            .ok_or_else(|| format!("{pr_id} is not a request the Foundry opened."))?;
        let label = merge::request_label(pull.provider, pull.pr_number);
        let again = merge::request_ref(pull.provider, pull.pr_number);
        self.log(
            "merge-step",
            json!({ "request": pr_id, "step": step.label() }),
        )
        .await?;
        let said = match step {
            NextStep::WaitForCi => {
                merge::wait_for_ci(&self.repo, pr_id).await.map_err(text)?;
                let then = if auto_merge::is_on(&self.repo, &factory_root(&self.workspace)).await {
                    "auto-merge is on, so it is merged once everything has passed."
                } else {
                    "nothing is merged by itself."
                };
                format!("Waiting for CI on {label}. A card says when it finishes; {then}")
            }
            NextStep::RerunCi => {
                let probe = self.probe(pr_id).await?;
                let restarted = merge::rerun_ci(&self.repo, probe, pr_id)
                    .await
                    .map_err(text)?;
                format!(
                    "Re-ran {restarted} failed CI run(s) on {label}. Use /merge {again} once they finish."
                )
            }
            NextStep::FixIt | NextStep::ReviewAgain | NextStep::FixConflicts => {
                let probe = self.probe(pr_id).await?;
                let sent = merge::send_back(&self.repo, probe, pr_id, step, self.ci_fix_cap)
                    .await
                    .map_err(text)?;
                let extra = if sent.extra_cycle {
                    " The CI-fix cap was reached, so this is one extra cycle, recorded in the audit log."
                } else {
                    ""
                };
                format!(
                    "{label} goes back to its coder ({}). It comes back for your /merge {again} \
                     when it is ready.{extra}",
                    step.label()
                )
            }
            NextStep::WaitForApproval => {
                format!("{label} waits for its approval. Use /merge {again} once it is approved.")
            }
            NextStep::MergeAnyway => {
                return Err("The risk step is confirmed in its own dialog.".to_string());
            }
        };
        Ok(Reply::Said(said))
    }

    async fn force_merge(
        &self,
        pr_id: &str,
        evidence: &MergeGateEvidence,
        ack: &ForceMergeAck,
    ) -> Result<Reply, String> {
        let label = request_label(evidence);
        let repository = repository_of(&self.workspace, pr_id)
            .ok_or_else(|| format!("The repository of {label} is not in this workspace."))?;
        let origin = remote::origin(&repository.path)
            .ok_or_else(|| format!("{} has no origin remote.", repository.name))?;
        self.log(
            "force-merge",
            json!({ "request": pr_id, "head_sha": evidence.head_sha, "bypassed": ack.bypassed_gates }),
        )
        .await?;
        let runner = (self.merge_runners)(evidence.provider);
        let target = MergeTarget {
            repo: Path::new(&repository.path),
            remote: &origin,
        };
        gated_merge::execute_force_merge(
            &self.repo,
            &target,
            evidence,
            &user(),
            ack,
            &*self.env,
            &runner,
        )
        .await
        .map_err(text)?;
        merge::record_merged(&self.repo, pr_id)
            .await
            .map_err(text)?;
        Ok(Reply::Said(format!("Force merged {label}.")))
    }

    async fn wake_or_dismiss(&self, dwarf: &str, wake: bool) -> Result<Reply, String> {
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(text)?;
        let wanted = dwarf.trim().to_lowercase();
        let number = super::chat_pane::slot_number(dwarf.trim());
        let slot = slots
            .iter()
            .find(|slot| {
                let name = slot.dwarf_name.to_lowercase();
                number == Some(slot.slot_index)
                    || name == wanted
                    || name.split_whitespace().next() == Some(wanted.as_str())
            })
            .ok_or_else(|| format!("No dwarf answers to {dwarf}."))?;
        if wake && slot.status != SlotStatus::TerminatedQuarters {
            return Ok(Reply::Said(format!(
                "{} is not in Quarters.",
                slot.dwarf_name
            )));
        }
        let command = if wake { "wake" } else { "dismiss" };
        self.log(command, json!({ "slot": slot.slot_index }))
            .await?;
        let done = if wake {
            self.runner.wake_slot(slot.slot_index).await
        } else {
            self.runner.terminate_slot(slot.slot_index).await
        };
        done.map_err(text)?;
        let change = if wake {
            "is called back"
        } else {
            "goes to Quarters"
        };
        Ok(Reply::Said(format!("{} {change}.", slot.dwarf_name)))
    }
}

/// What the user is told about a `/build` step.
fn built(step: BuildStep) -> Reply {
    Reply::Said(match step {
        BuildStep::Built {
            sprint,
            changed: false,
        } => {
            format!("{sprint} is approved for building. {DELIVERY}")
        }
        BuildStep::Built {
            sprint,
            changed: true,
        } => {
            format!("{sprint} now holds the plan and is approved for building. {DELIVERY}")
        }
        BuildStep::Offered { prompt, .. } => prompt,
        BuildStep::Declined { spec } => format!("Not building {spec}: nothing was changed."),
    })
}
