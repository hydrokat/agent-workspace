//! The Foundry orchestrator: a single coordinator that applies lifecycle commands
//! one at a time, keeps the phase in `factory_state:main`, and records who did what.

pub mod act;
pub mod auto_merge;
pub mod build_gate;
pub mod cancel;
pub mod cleanup;
pub mod contract;
pub mod delivery;
pub mod idle;
pub mod intake;
pub mod integrator;
pub mod kb_resolver;
pub mod merge;
pub mod plan_diff;
pub mod plan_review;
pub mod planner;
pub mod pr_status;
pub mod preempt;
pub mod recovery;
pub mod scheduler;
pub mod staffing;
pub mod staging;
pub mod state_machine;
pub mod supervisor;
pub mod vcs_poller;
pub mod verify;

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use self::state_machine::{Facts, FoundryPhase, OrchestratorError, TransitionCommand, transition};
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::{MarkdownSync, SyncReport};
use crate::foundry::store::{FoundryDb, FoundryDbError, Write};

const INBOX_CAPACITY: usize = 32;
const STATE_SUBJECT: &str = "factory_state:main";
/// `tech_role` values of the agents woken to deliver a finished sprint.
const DELIVERY_ROLES: [&str; 3] = ["integrator", "reviewer", "delivery"];

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

#[derive(Debug, Clone)]
pub struct TransitionRequest {
    pub command: TransitionCommand,
    pub actor: Actor,
    pub correlation_id: Option<String>,
}

/// A change to the preempt stack made in the same write as the transition.
#[derive(Debug, Clone)]
pub(crate) enum StateEffect {
    None,
    /// With `TriggerHotfix`: push the frame and make the hotfix the current sprint.
    Preempt {
        frame: PreemptFrame,
        hotfix_sprint: String,
        records: Vec<Write>,
    },
    /// With `HotfixCompleted`: pop the top frame and restore its spec and sprint.
    Resume,
    /// With `PlanningFinished`: the phase folder the planner wrote for the
    /// reserved spec id.
    PlannedSpec(String),
    /// With `CancelSprint`: the tasks and questions the sprint leaves behind.
    Cancel {
        records: Vec<Write>,
    },
}

impl StateEffect {
    fn fits(&self, command: &TransitionCommand) -> bool {
        matches!(
            (self, command),
            (Self::None, _)
                | (Self::Preempt { .. }, TransitionCommand::TriggerHotfix)
                | (Self::Resume, TransitionCommand::HotfixCompleted)
                | (Self::PlannedSpec(_), TransitionCommand::PlanningFinished)
                | (Self::Cancel { .. }, TransitionCommand::CancelSprint)
        )
    }

    fn label(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Preempt { .. } => json!("preempt"),
            Self::Resume => json!("resume"),
            Self::PlannedSpec(_) => json!("planned-spec"),
            Self::Cancel { .. } => json!("cancel"),
        }
    }
}

fn phase_name(phase: FoundryPhase) -> Value {
    serde_json::to_value(phase).unwrap_or(Value::Null)
}

/// The phase a hotfix interrupted, from the top of the preempt stack. A frame
/// written without a phase is judged from what it paused.
fn interrupted_phase(state: &FactoryState) -> Option<FoundryPhase> {
    let frame = state.preempt_stack.last()?;
    if frame.phase.is_some() {
        frame.phase
    } else if frame.sprint_id.is_some() {
        Some(FoundryPhase::ExecutingSprint)
    } else if frame.spec_id.is_some() {
        Some(FoundryPhase::PlanReview)
    } else {
        None
    }
}

fn sync_summary(report: &SyncReport) -> Value {
    json!({
        "added": report.diff.added.len(),
        "updated": report.diff.updated.len(),
        "removed": report.diff.removed.len(),
        "rejected": report.rejected.len(),
    })
}

/// Rejected files that belong to the work about to start. A broken plan elsewhere
/// in the workspace does not stop this sprint.
fn rejection_for(report: &SyncReport, spec: Option<&str>, sprint: &str) -> Option<String> {
    let in_scope = |path: &str| {
        let under = |dir: String| path == dir || path.starts_with(&format!("{dir}/"));
        spec.is_some_and(|spec| under(format!("specs/{spec}")))
            || under(format!("sprints/{sprint}"))
    };
    report
        .rejected
        .iter()
        .find(|(path, _)| in_scope(path))
        .map(|(path, error)| format!("{path}: {error}"))
}

pub struct Orchestrator<D: FoundryDb> {
    repo: Repo<D>,
    sync: Arc<MarkdownSync<D>>,
    serial: Mutex<()>,
}

impl<D: FoundryDb> Orchestrator<D> {
    pub fn new(repo: Repo<D>, sync: Arc<MarkdownSync<D>>) -> Self {
        Self {
            repo,
            sync,
            serial: Mutex::new(()),
        }
    }

    /// Applies one command. Commands are applied one at a time, in arrival order.
    /// A refused command changes nothing and leaves an audit record.
    pub async fn apply(
        &self,
        request: TransitionRequest,
    ) -> Result<FactoryState, OrchestratorError> {
        self.apply_with(request, StateEffect::None).await
    }

    /// Whether `actor` may issue `command` in the current phase, without changing
    /// anything. A refusal is audited like one from `apply`.
    pub(crate) async fn check(
        &self,
        command: &TransitionCommand,
        actor: &Actor,
    ) -> Result<FactoryState, OrchestratorError> {
        let _serial = self.serial.lock().await;
        let state = self.repo.factory_state().await.map_err(storage)?;
        let facts = Facts {
            preempt_depth: state.preempt_stack.len(),
            resume_phase: interrupted_phase(&state),
        };
        if let Err(error) = transition(state.status, command, actor.kind, &facts) {
            let correlation_id = uuid::Uuid::new_v4().to_string();
            self.record_refusal(actor, command, &correlation_id, &error)
                .await;
            return Err(error);
        }
        Ok(state)
    }

    pub(crate) async fn apply_with(
        &self,
        request: TransitionRequest,
        effect: StateEffect,
    ) -> Result<FactoryState, OrchestratorError> {
        let _serial = self.serial.lock().await;
        let TransitionRequest {
            command,
            actor,
            correlation_id,
        } = request;
        let correlation_id = correlation_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let state = self.repo.factory_state().await.map_err(storage)?;
        let facts = Facts {
            preempt_depth: state.preempt_stack.len(),
            resume_phase: interrupted_phase(&state),
        };
        let outcome = if !effect.fits(&command) {
            Err(OrchestratorError::PreconditionFailed(
                "the stack change does not belong to this command",
            ))
        } else if let StateEffect::PlannedSpec(spec) = &effect
            && let Err(error) = state_machine::valid_id(spec)
        {
            Err(error)
        } else if matches!(effect, StateEffect::Resume) && state.preempt_stack.is_empty() {
            Err(OrchestratorError::NotReady(
                "no hotfix has interrupted anything".to_string(),
            ))
        } else {
            self.decide(&state, &command, actor.kind, &facts).await
        };
        let (next, sync) = match outcome {
            Ok(decided) => decided,
            Err(error) => {
                self.record_refusal(&actor, &command, &correlation_id, &error)
                    .await;
                return Err(error);
            }
        };

        let mut updated = state.clone();
        updated.status = next;
        match &command {
            TransitionCommand::ReadyForPlanning { spec } => {
                updated.current_spec = Some(spec.clone())
            }
            TransitionCommand::ReadyForImplementation { sprint } => {
                updated.current_sprint = Some(sprint.clone());
            }
            TransitionCommand::PivotOrReject => updated.current_spec = None,
            TransitionCommand::CancelSprint => {
                updated.current_spec = None;
                updated.current_sprint = None;
                updated.paused = false;
            }
            TransitionCommand::CleanupFinished { .. } => {
                updated.current_spec = None;
                updated.current_sprint = None;
            }
            _ => {}
        }
        match &effect {
            StateEffect::None | StateEffect::Cancel { .. } => {}
            StateEffect::Preempt {
                frame,
                hotfix_sprint,
                ..
            } => {
                updated.preempt_stack.push(frame.clone());
                updated.current_sprint = Some(hotfix_sprint.clone());
                updated.current_spec = None;
            }
            StateEffect::PlannedSpec(spec) => updated.current_spec = Some(spec.clone()),
            StateEffect::Resume => {
                if let Some(frame) = updated.preempt_stack.pop() {
                    updated.rebase_due.extend(frame.paused_tasks);
                    updated.current_spec = frame.spec_id;
                    updated.current_sprint = frame.sprint_id;
                }
            }
        }

        self.repo
            .audit(
                actor,
                "orchestrator.transition",
                STATE_SUBJECT,
                json!({
                    "command": command.name(),
                    "from": phase_name(state.status),
                    "to": phase_name(next),
                    "spec": updated.current_spec,
                    "sprint": updated.current_sprint,
                    "correlation_id": correlation_id,
                    "effect": effect.label(),
                    "sync": sync,
                }),
            )
            .await
            .map_err(storage)?;
        let mut writes = vec![self.repo.upsert_write(updated.clone()).map_err(storage)?];
        match effect {
            StateEffect::Preempt { records, .. } | StateEffect::Cancel { records } => {
                writes.extend(records);
            }
            StateEffect::Resume => writes.extend(self.unpaused(&updated).await?),
            StateEffect::None | StateEffect::PlannedSpec(_) => {}
        }
        self.repo.db().apply(writes).await.map_err(storage)?;
        Ok(updated)
    }

    /// The write that reopens the sprint a resumed hotfix had paused.
    async fn unpaused(&self, state: &FactoryState) -> Result<Option<Write>, OrchestratorError> {
        let Some(sprint) = &state.current_sprint else {
            return Ok(None);
        };
        match self
            .repo
            .get::<SprintRecord>(sprint)
            .await
            .map_err(storage)?
        {
            Some(mut record) if record.status == preempt::PAUSED_SPRINT => {
                record.status = "open".to_string();
                Ok(Some(self.repo.upsert_write(record).map_err(storage)?))
            }
            _ => Ok(None),
        }
    }

    async fn decide(
        &self,
        state: &FactoryState,
        command: &TransitionCommand,
        actor: ActorKind,
        facts: &Facts,
    ) -> Result<(FoundryPhase, Value), OrchestratorError> {
        let next = transition(state.status, command, actor, facts)?;
        let wants_sync = matches!(
            next,
            FoundryPhase::PlanReview | FoundryPhase::ExecutingSprint
        ) && next != state.status;
        if !wants_sync {
            return Ok((next, Value::Null));
        }
        let report = self
            .sync
            .sync_all()
            .await
            .map_err(|e| OrchestratorError::Sync(e.to_string()))?;
        if let TransitionCommand::ReadyForImplementation { sprint } = command
            && let Some(reason) = rejection_for(&report, state.current_spec.as_deref(), sprint)
        {
            return Err(OrchestratorError::PlanRejected(reason));
        }
        Ok((next, sync_summary(&report)))
    }

    /// Refusals are worth keeping, but never worth hiding the refusal behind a
    /// storage error.
    async fn record_refusal(
        &self,
        actor: &Actor,
        command: &TransitionCommand,
        correlation_id: &str,
        error: &OrchestratorError,
    ) {
        let _ = self
            .repo
            .audit(
                actor.clone(),
                "orchestrator.refused",
                STATE_SUBJECT,
                json!({
                    "command": command.name(),
                    "reason": error.to_string(),
                    "correlation_id": correlation_id,
                }),
            )
            .await;
    }

    /// Wakes the agents that deliver a sprint once all of its coding is finished:
    /// each gets a `SUMMON` and then a `DELIVERY` message. Returns the ids sent;
    /// calling it again sends nothing new.
    pub async fn hand_off_delivery(&self, sprint: &str) -> Result<Vec<String>, OrchestratorError> {
        let _serial = self.serial.lock().await;
        let state = self.repo.factory_state().await.map_err(storage)?;
        if state.status != FoundryPhase::ExecutingSprint
            || state.current_sprint.as_deref() != Some(sprint)
        {
            return Err(OrchestratorError::NotReady(format!(
                "{sprint} is not the sprint being executed"
            )));
        }
        let mut tasks: Vec<TaskRecord> = self.repo.list().await.map_err(storage)?;
        tasks.retain(|task| task.sprint.as_deref() == Some(sprint));
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        if tasks.is_empty() || !tasks.iter().all(|task| task.status.is_finished()) {
            return Err(OrchestratorError::NotReady(format!(
                "coding for {sprint} is not finished"
            )));
        }

        let payload = json!({
            "sprint": sprint,
            "tasks": tasks.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(),
        });
        let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
        let now = self.repo.now();
        let mut sent = Vec::new();
        for slot in slots
            .iter()
            // `integrator / qa` is an integrator.
            .filter(|slot| {
                let role = slot.tech_role.to_lowercase();
                let first = role.split('/').next().unwrap_or_default().trim();
                DELIVERY_ROLES.contains(&first)
            })
        {
            for (offset, (kind, label)) in [
                (MessageKind::Summon, "summon"),
                (MessageKind::Delivery, "delivery"),
            ]
            .into_iter()
            .enumerate()
            {
                let id = format!("handoff-{sprint}-{}-{label}", slot.slot_index);
                if self
                    .repo
                    .get::<AgentMessageRecord>(&id)
                    .await
                    .map_err(storage)?
                    .is_some()
                {
                    continue;
                }
                self.repo
                    .send_message(AgentMessageRecord {
                        id: id.clone(),
                        from_slot: None,
                        to_slot: slot.slot_index,
                        sprint: Some(sprint.to_string()),
                        task: None,
                        kind,
                        payload: payload.clone(),
                        status: MessageStatus::Unread,
                        created_at: now + offset as f64 * 0.001,
                    })
                    .await
                    .map_err(storage)?;
                sent.push(id);
            }
        }
        if !sent.is_empty() {
            self.repo
                .audit(
                    Actor {
                        kind: ActorKind::System,
                        id: "orchestrator".to_string(),
                    },
                    "orchestrator.handoff",
                    sprint,
                    json!({ "messages": sent }),
                )
                .await
                .map_err(storage)?;
        }
        Ok(sent)
    }
}

type Reply = oneshot::Sender<Result<FactoryState, OrchestratorError>>;

#[derive(Clone)]
pub struct OrchestratorHandle {
    inbox: mpsc::Sender<(TransitionRequest, Reply)>,
}

impl OrchestratorHandle {
    pub async fn submit(
        &self,
        request: TransitionRequest,
    ) -> Result<FactoryState, OrchestratorError> {
        let (reply, answer) = oneshot::channel();
        self.inbox
            .send((request, reply))
            .await
            .map_err(|_| OrchestratorError::Stopped)?;
        answer.await.map_err(|_| OrchestratorError::Stopped)?
    }
}

impl<D: FoundryDb> Orchestrator<D> {
    /// Runs the coordinator as a task that serves its inbox until every handle is dropped.
    pub fn spawn(self) -> (OrchestratorHandle, JoinHandle<()>) {
        let (inbox, mut requests) = mpsc::channel::<(TransitionRequest, Reply)>(INBOX_CAPACITY);
        let task = tokio::spawn(async move {
            while let Some((request, reply)) = requests.recv().await {
                let _ = reply.send(self.apply(request).await);
            }
        });
        (OrchestratorHandle { inbox }, task)
    }
}
