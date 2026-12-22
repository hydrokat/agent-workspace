//! What the user's commands and answers do. Each runs off the render path and
//! reports back in the chat.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::factory::approval::{AGENT_ENV_VARS, Caller, require_user};
use crate::factory::broker::git::{AllowedGitSubcommand, run_git};
use crate::factory::commands::lookup_tmux_pane_role;
use crate::foundry::config::FactoryConfig;
use crate::foundry::git::worktrees::{SystemGit, WorktreeManager};
use crate::foundry::orchestrator::build_gate::{BuildGate, BuildStep, SprintTool};
use crate::foundry::orchestrator::intake::{Assessment, Choice, IdeaIntake, label};
use crate::foundry::orchestrator::integrator::{Integrator, IntegratorConfig};
use crate::foundry::orchestrator::plan_review::{Lint, PlanResult, PlanReview, ReviewError};
use crate::foundry::orchestrator::planner::{Planner, PlannerConfig};
use crate::foundry::orchestrator::preempt::{PreemptConfig, Preemptor, WorkerControl};
use crate::foundry::orchestrator::scheduler::TaskScheduler;
use crate::foundry::orchestrator::state_machine::{OrchestratorError, TransitionCommand};
use crate::foundry::orchestrator::vcs_poller::repository_of;
use crate::foundry::orchestrator::{Orchestrator, TransitionRequest};
use crate::foundry::runner::AgentRunner;
use crate::foundry::runner::env::SignIn;
use crate::foundry::runner::session::{RunnerConfig, WorkerRunner};
use crate::foundry::runner::sidecar::InstalledRunner;
use crate::foundry::store::bootstrap::factory_root;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::store::{FoundryDb, FoundryDbError};
use crate::foundry::tui::inspect_overlay::read_tail;
use crate::prs::gated_merge::{self, ForceMergeAck, MergeGateEvidence, MergeTarget};
use crate::prs::{CliRunner, VcsProvider as ItemProvider, remote, repos};

const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_LISTED: usize = 10;
const NO_AGENT: &str = "No agent is started from this screen yet.";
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
    PrepareForceMerge {
        pr_id: String,
    },
    ForceMerge {
        pr_id: String,
        evidence: MergeGateEvidence,
        ack: ForceMergeAck,
    },
    Wake(String),
    Dismiss(String),
    Inspect {
        slot: u32,
    },
}

#[derive(Debug)]
pub enum Reply {
    Said(String),
    Failed(String),
    ConfirmForceMerge {
        pr_id: String,
        evidence: MergeGateEvidence,
    },
    Log {
        slot: u32,
        lines: Vec<String>,
    },
}

pub type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// The agent role of a tmux pane, if it has one.
pub type PaneRoles = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type MergeRunners = Arc<dyn Fn(ItemProvider) -> CliRunner + Send + Sync>;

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
}

impl<D: FoundryDb> Executor<D> {
    pub fn new(repo: Repo<D>, sync: Arc<MarkdownSync<D>>, workspace: PathBuf) -> Self {
        let factory_dir = factory_root(&workspace);
        let agents = InstalledRunner::discover(repo.clone(), factory_dir, SignIn::ApiKey);
        Self::with_agents(repo, sync, workspace, Arc::new(agents))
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
        }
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

    pub async fn execute(&self, action: Action) -> Vec<Reply> {
        if let Action::Inspect { slot } = action {
            let lines = self.tail(slot).await.unwrap_or_else(|why| vec![why]);
            return vec![Reply::Log { slot, lines }];
        }
        if let Some(refusal) = self.agent_refusal() {
            return vec![Reply::Failed(refusal)];
        }
        match self.run(action).await {
            Ok(reply) => vec![reply],
            Err(error) => vec![Reply::Failed(error)],
        }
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
            Action::PrepareForceMerge { pr_id } => self.prepare_force_merge(pr_id).await,
            Action::ForceMerge {
                pr_id,
                evidence,
                ack,
            } => self.force_merge(&pr_id, &evidence, &ack).await,
            Action::Wake(dwarf) => self.wake_or_dismiss(&dwarf, true).await,
            Action::Dismiss(dwarf) => self.wake_or_dismiss(&dwarf, false).await,
            Action::Inspect { slot } => self
                .tail(slot)
                .await
                .map(|lines| Reply::Log { slot, lines }),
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
                "{} is assessed: pick an option on its card.",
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
                let lead = format!("{}: planning {spec} with \"{option}\".", label(&idea));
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

    async fn build(&self, sprint: Option<String>) -> Result<Reply, String> {
        self.log("build", json!({ "sprint": sprint })).await?;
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
        .trigger_hotfix(user(), description, head.trim())
        .await
        .map_err(text)?;
        Ok(Reply::Said(format!(
            "Hotfix {} opened on {} in {}. {NO_AGENT}",
            started.id,
            started.worktree.branch,
            started.worktree.path.display()
        )))
    }

    async fn prepare_force_merge(&self, pr_id: String) -> Result<Reply, String> {
        let config = IntegratorConfig::new(None).map_err(text)?;
        let evidence = Integrator::new(self.repo.clone(), config)
            .merge_evidence(&pr_id)
            .await
            .map_err(text)?;
        Ok(Reply::ConfirmForceMerge { pr_id, evidence })
    }

    async fn record_merged(&self, pr_id: &str) -> Result<(), FoundryDbError> {
        let pull = self
            .repo
            .update::<PullRequestRecord>(pr_id, |p| p.state = PrState::Merged)
            .await?;
        if let Some(task) = pull.and_then(|p| p.task) {
            self.repo
                .update::<TaskRecord>(&task, |t| t.status = TaskStatus::Merged)
                .await?;
        }
        Ok(())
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
        self.record_merged(pr_id).await.map_err(text)?;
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
