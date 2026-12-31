//! The Foundry lifecycle as a pure function. Everything that touches the database,
//! the clock or the file system lives in the loop that calls it.

use crate::foundry::store::models::{ActorKind, FactoryStatus};

pub type FoundryPhase = FactoryStatus;

/// Hotfixes that may be stacked on one another.
pub const MAX_PREEMPT_DEPTH: usize = 4;

const MAX_ID_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OrchestratorError {
    #[error("{command} is for the user only")]
    UserOnlyGate { command: &'static str },
    #[error("{command} may only be reported by the system or the user")]
    ActorNotAllowed { command: &'static str },
    #[error("{command} is not allowed while the phase is {from:?}")]
    IllegalTransition {
        from: FoundryPhase,
        command: &'static str,
    },
    #[error("{0}")]
    PreconditionFailed(&'static str),
    #[error("the preempt stack is full ({0} hotfixes)")]
    PreemptStackFull(usize),
    #[error("{0:?} is not a valid id")]
    InvalidId(String),
    #[error("the plan was rejected: {0}")]
    PlanRejected(String),
    #[error("sync failed: {0}")]
    Sync(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("not ready: {0}")]
    NotReady(String),
    #[error("{0:?} is not one of the provided choices")]
    NotAChoice(String),
    #[error("{0} already exists")]
    AlreadyExists(String),
    #[error("refusing an unsafe path: {0}")]
    Unsafe(String),
    #[error("git failed: {0}")]
    Git(String),
    #[error("the orchestrator has stopped")]
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionCommand {
    IdeaReceived,
    ReadyForPlanning {
        spec: String,
    },
    PlanningFinished,
    PivotOrReject,
    /// The user sends the plan back to the planner with a note.
    RevisePlan,
    ReadyForImplementation {
        sprint: String,
    },
    /// Every task of the sprint is merged: staging is verified next.
    SprintMerged,
    /// Staging failed and a deploy-fix task was queued: the sprint runs again.
    StagingFailed,
    SprintDelivered {
        prs_merged: bool,
        staging_ok: bool,
    },
    CleanupFinished {
        tree_clean: bool,
    },
    TriggerHotfix,
    HotfixCompleted,
    /// The user ends a running or stuck sprint.
    CancelSprint,
}

impl TransitionCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::IdeaReceived => "IdeaReceived",
            Self::ReadyForPlanning { .. } => "ReadyForPlanning",
            Self::PlanningFinished => "PlanningFinished",
            Self::PivotOrReject => "PivotOrReject",
            Self::RevisePlan => "RevisePlan",
            Self::ReadyForImplementation { .. } => "ReadyForImplementation",
            Self::SprintMerged => "SprintMerged",
            Self::StagingFailed => "StagingFailed",
            Self::SprintDelivered { .. } => "SprintDelivered",
            Self::CleanupFinished { .. } => "CleanupFinished",
            Self::TriggerHotfix => "TriggerHotfix",
            Self::HotfixCompleted => "HotfixCompleted",
            Self::CancelSprint => "CancelSprint",
        }
    }

    /// Approval gates: no agent and no automation may pass them.
    fn user_only(&self) -> bool {
        matches!(
            self,
            Self::ReadyForPlanning { .. }
                | Self::ReadyForImplementation { .. }
                | Self::PivotOrReject
                | Self::RevisePlan
                | Self::TriggerHotfix
                | Self::CancelSprint
        )
    }

    /// Facts the orchestrator establishes itself, which an agent could only claim.
    fn reported_facts(&self) -> bool {
        matches!(
            self,
            Self::SprintMerged
                | Self::StagingFailed
                | Self::SprintDelivered { .. }
                | Self::CleanupFinished { .. }
                | Self::HotfixCompleted
        )
    }

    fn validate(&self) -> Result<(), OrchestratorError> {
        match self {
            Self::ReadyForPlanning { spec: id } | Self::ReadyForImplementation { sprint: id } => {
                valid_id(id)
            }
            _ => Ok(()),
        }
    }
}

pub(crate) fn valid_id(id: &str) -> Result<(), OrchestratorError> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let leading = id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    if id.len() > MAX_ID_LEN || !leading || !id.chars().all(allowed) || id.contains("..") {
        return Err(OrchestratorError::InvalidId(id.to_string()));
    }
    Ok(())
}

/// What the loop knows about the stored state when it asks for a transition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Hotfixes already on the preempt stack.
    pub preempt_depth: usize,
    /// The phase the top of the preempt stack interrupted, if any.
    pub resume_phase: Option<FoundryPhase>,
}

pub fn transition(
    current: FoundryPhase,
    command: &TransitionCommand,
    actor: ActorKind,
    facts: &Facts,
) -> Result<FoundryPhase, OrchestratorError> {
    use FactoryStatus::*;
    use TransitionCommand as C;

    let name = command.name();
    if command.user_only() && actor != ActorKind::User {
        return Err(OrchestratorError::UserOnlyGate { command: name });
    }
    if command.reported_facts() && actor == ActorKind::Agent {
        return Err(OrchestratorError::ActorNotAllowed { command: name });
    }
    command.validate()?;

    let illegal = || OrchestratorError::IllegalTransition {
        from: current,
        command: name,
    };
    match (current, command) {
        (Idle | IdeaIntake, C::IdeaReceived) => Ok(IdeaIntake),
        (Idle | IdeaIntake, C::ReadyForPlanning { .. }) => Ok(Planning),
        (Planning, C::PlanningFinished) => Ok(PlanReview),
        (PlanReview | Planning, C::PivotOrReject) => Ok(Idle),
        (PlanReview | Planning, C::RevisePlan) => Ok(Planning),
        (PlanReview, C::ReadyForImplementation { .. }) => Ok(ExecutingSprint),
        (ExecutingSprint, C::SprintMerged) => Ok(Verifying),
        (Verifying, C::StagingFailed) => Ok(ExecutingSprint),
        (
            ExecutingSprint | Verifying,
            C::SprintDelivered {
                prs_merged,
                staging_ok,
            },
        ) => {
            if !prs_merged {
                return Err(OrchestratorError::PreconditionFailed(
                    "every pull request of the sprint must be merged",
                ));
            }
            if !staging_ok {
                return Err(OrchestratorError::PreconditionFailed(
                    "staging must pass before the sprint is cleaned up",
                ));
            }
            Ok(Cleanup)
        }
        (Cleanup, C::CleanupFinished { tree_clean }) => {
            if !tree_clean {
                return Err(OrchestratorError::PreconditionFailed(
                    "the working tree must be clean before the sprint completes",
                ));
            }
            Ok(Idle)
        }
        (_, C::TriggerHotfix) => {
            if facts.preempt_depth >= MAX_PREEMPT_DEPTH {
                return Err(OrchestratorError::PreemptStackFull(facts.preempt_depth));
            }
            Ok(HotfixPreempt)
        }
        (HotfixPreempt, C::HotfixCompleted) => Ok(facts.resume_phase.unwrap_or(Idle)),
        (ExecutingSprint | Verifying | Cleanup, C::CancelSprint) => Ok(Idle),
        (HotfixPreempt, C::CancelSprint) => Err(OrchestratorError::PreconditionFailed(
            "a hotfix is running: finish it, then cancel the sprint",
        )),
        _ => Err(illegal()),
    }
}
