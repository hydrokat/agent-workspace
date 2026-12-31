//! Typed records. Each carries its own record id, which is not part of the stored body.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{FoundryDbError, MAX_DOCUMENT_BYTES, Table};
use crate::factory::redact::{RedactContext, redact};

pub const FACTORY_STATE_ID: &str = "main";
pub const WORKSPACE_META_ID: &str = "main";
pub const FOUNDRY_TUI_STATE_ID: &str = "main";
pub const DEFAULT_MAX_WORKERS: u32 = 5;
pub const FOUNDRY_ROOMS: [&str; 6] = [
    "FORGE", "WORKSHOP", "ARCHIVES", "TAVERN", "DEPOT", "BASTION",
];
pub const FOUNDRY_TABS: [&str; 7] = [
    "FORTRESS", "QUERIES", "SPRINTS", "SPECS", "TASKS", "PRS", "SETTINGS",
];
pub const FOUNDRY_THEMES: [&str; 4] = ["foundry", "phosphor", "ice", "crimson"];

pub trait Record: Serialize + DeserializeOwned + Send + Sized {
    const TABLE: Table;
    fn id(&self) -> &str;
    fn set_id(&mut self, id: String);
    /// Removes secret-shaped text from free-text fields before the record is stored.
    fn scrub(&mut self, _context: &RedactContext) {}
    fn validate(&self) -> Result<(), FoundryDbError> {
        Ok(())
    }
}

macro_rules! record_id {
    () => {
        fn id(&self) -> &str {
            &self.id
        }

        fn set_id(&mut self, id: String) {
            self.id = id;
        }
    };
}

fn scrub_text(text: &mut String, context: &RedactContext) {
    *text = redact(text, context).into_string();
}

fn scrub_option(text: &mut Option<String>, context: &RedactContext) {
    if let Some(text) = text {
        scrub_text(text, context);
    }
}

/// A git or SHA-256 digest under a key that says so, which the redactor would
/// otherwise take for a high-entropy secret.
fn is_digest(key: &str, value: &Value) -> bool {
    let named = ["sha", "hash", "commit", "checksum", "digest"]
        .iter()
        .any(|n| key.contains(n));
    named
        && value.as_str().is_some_and(|text| {
            matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

pub(crate) fn scrub_json(value: &mut Value, context: &RedactContext) {
    match value {
        Value::String(text) => scrub_text(text, context),
        Value::Array(items) => items.iter_mut().for_each(|v| scrub_json(v, context)),
        Value::Object(map) => map
            .iter_mut()
            .filter(|(key, v)| !is_digest(key, v))
            .for_each(|(_, v)| scrub_json(v, context)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn require_finite(values: &[f64]) -> Result<(), FoundryDbError> {
    if values.iter().all(|v| v.is_finite()) {
        return Ok(());
    }
    Err(FoundryDbError::InvalidInput(
        "numbers must be finite".to_string(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Agent,
    System,
}

/// Has no default: a record without an explicit actor kind does not deserialize.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: String,
}

macro_rules! screaming {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
        pub enum $name {
            $($variant),+
        }
    };
}

screaming!(FactoryStatus {
    Idle,
    IdeaIntake,
    Planning,
    PlanReview,
    ExecutingSprint,
    Verifying,
    Cleanup,
    HotfixPreempt,
});
screaming!(TaskStatus {
    Queued,
    Coding,
    PrOpen,
    InReview,
    Remediating,
    WaitingCi,
    MergeReady,
    Merged,
    BlockedUser,
    Failed,
});

impl TaskStatus {
    /// Coding is finished and the pull request is on its way to the merge.
    pub fn awaits_merge(self) -> bool {
        matches!(
            self,
            Self::PrOpen | Self::InReview | Self::Remediating | Self::WaitingCi | Self::MergeReady
        )
    }

    /// Coding is finished: the pull request is open or merged.
    pub fn is_finished(self) -> bool {
        self.awaits_merge() || self == Self::Merged
    }

    /// From coding on, the Foundry owns the status and a Markdown edit does not
    /// override it.
    pub fn is_foundry_owned(self) -> bool {
        self == Self::Coding || self.is_finished()
    }
}
screaming!(QuestionKind {
    Decision,
    ReviewAmbiguity,
    CiRunnerIssue,
});
screaming!(QuestionStatus {
    Pending,
    Processing,
    Answered,
    Dismissed,
});
screaming!(QuestionSeverity {
    Critical,
    Destructive,
    Escalated,
});
screaming!(SlotStatus {
    Working,
    IdlePub,
    BlockedUser,
    PausedHotfix,
    TerminatedQuarters,
    WakingUp,
    Error,
});
screaming!(SlotRole {
    Planner,
    Coder,
    Reviewer,
    Integrator,
    Hotfixer,
});

impl SlotRole {
    /// The delivery role of a slot's fixed technical role; the orchestrator has none.
    pub fn for_tech_role(tech_role: &str) -> Option<Self> {
        let role = tech_role.to_ascii_lowercase();
        if role == "orchestrator" {
            None
        } else if role.contains("integrator") {
            Some(Self::Integrator)
        } else if role.contains("planner") {
            Some(Self::Planner)
        } else if role.contains("qa") || role.contains("review") {
            Some(Self::Reviewer)
        } else if role.contains("hotfix") {
            Some(Self::Hotfixer)
        } else {
            Some(Self::Coder)
        }
    }
}
screaming!(ReviewVerdict {
    Pass,
    ChangesRequested,
    Blocked,
});
screaming!(DeployStatus {
    Pending,
    Deploying,
    Probing,
    Healthy,
    Failed,
    TimedOut,
});
screaming!(IdeaStatus {
    Inbox,
    Assessing,
    Assessed,
    Chosen,
    Rejected,
});
screaming!(RunnerType {
    LocalWorktree,
    GithubActions,
    GitlabCi,
});
screaming!(PrState {
    Open,
    Merged,
    Closed,
});
screaming!(KbResolution {
    Resolved,
    Vague,
    NotFound,
});
screaming!(MessageKind {
    Handoff,
    Summon,
    ReviewRequest,
    PrReady,
    Delivery,
    StatusNote,
});
screaming!(MessageStatus { Unread, Acked });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VcsProvider {
    Github,
    Gitlab,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreemptFrame {
    #[serde(default)]
    pub sprint_id: Option<String>,
    #[serde(default)]
    pub spec_id: Option<String>,
    pub paused_tasks: Vec<String>,
    pub paused_at: f64,
    /// The phase the hotfix interrupted, which resuming returns to.
    #[serde(default)]
    pub phase: Option<FactoryStatus>,
    #[serde(default)]
    pub hotfix_id: Option<String>,
    /// The commits that hold each paused task's unfinished work.
    #[serde(default)]
    pub checkpoints: Vec<PreemptCheckpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreemptCheckpoint {
    pub task: String,
    pub branch: String,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactoryState {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub status: FactoryStatus,
    pub current_spec: Option<String>,
    pub current_sprint: Option<String>,
    pub max_workers: u32,
    pub preempt_stack: Vec<PreemptFrame>,
    /// `/abort` during a sprint: nothing new starts until `/build`.
    #[serde(default)]
    pub paused: bool,
    /// Factory Mode's data has been imported.
    #[serde(default)]
    pub legacy_imported: bool,
    /// Tasks a finished hotfix paused, to be rebased before their coder runs again.
    #[serde(default)]
    pub rebase_due: Vec<String>,
}

impl Default for FactoryState {
    fn default() -> Self {
        Self {
            id: FACTORY_STATE_ID.to_string(),
            status: FactoryStatus::Idle,
            current_spec: None,
            current_sprint: None,
            max_workers: DEFAULT_MAX_WORKERS,
            preempt_stack: Vec::new(),
            paused: false,
            legacy_imported: false,
            rebase_due: Vec::new(),
        }
    }
}

impl Record for FactoryState {
    const TABLE: Table = Table::FactoryState;
    record_id!();
}

macro_rules! plan_record {
    ($name:ident, $table:expr) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct $name {
            #[serde(default, skip_serializing)]
            pub id: String,
            pub file_path: String,
            pub content_hash: String,
            pub status: String,
            pub progress_pct: f64,
            pub is_hotfix: bool,
            pub staging_url: Option<String>,
            pub synced_at: f64,
        }

        impl Record for $name {
            const TABLE: Table = $table;
            record_id!();

            fn scrub(&mut self, context: &RedactContext) {
                scrub_option(&mut self.staging_url, context);
            }

            fn validate(&self) -> Result<(), FoundryDbError> {
                require_finite(&[self.progress_pct, self.synced_at])
            }
        }
    };
}

plan_record!(SpecRecord, Table::Spec);
plan_record!(SprintRecord, Table::Sprint);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub spec: Option<String>,
    pub sprint: Option<String>,
    pub code: String,
    pub title: String,
    pub file_path: Option<String>,
    pub content_hash: Option<String>,
    pub owned_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub verify_cmd: Option<String>,
    pub status: TaskStatus,
    pub objectives_done: u32,
    pub objectives_total: u32,
    pub progress_pct: f64,
    pub worktree_path: Option<String>,
    pub branch_name: Option<String>,
    pub retry_count: u32,
    pub review_rounds: u32,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub assignee: Option<String>,
}

impl Record for TaskRecord {
    const TABLE: Table = Table::Task;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.title, context);
        scrub_option(&mut self.verify_cmd, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        require_finite(&[self.progress_pct])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub sprint: Option<String>,
    pub task: Option<String>,
    pub kind: QuestionKind,
    pub prompt: String,
    pub options: Vec<String>,
    pub answer: Option<String>,
    pub kb_checked_paths: Vec<String>,
    pub kb_vagueness_reason: Option<String>,
    pub status: QuestionStatus,
    pub actor: Actor,
    #[serde(default)]
    pub severity: Option<QuestionSeverity>,
    #[serde(default)]
    pub progress_pct: u8,
    #[serde(default)]
    pub resolved_at: Option<f64>,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
}

impl TaskRecord {
    /// Moves the task on, unless its request was merged: no agent's run takes a
    /// recorded merge back.
    pub fn move_to(&mut self, status: TaskStatus) {
        if self.status != TaskStatus::Merged {
            self.status = status;
        }
    }
}

impl QuestionRecord {
    /// Still waiting for the user. An agent's suggested answer leaves it in progress.
    pub fn is_open(&self) -> bool {
        matches!(
            self.status,
            QuestionStatus::Pending | QuestionStatus::Processing
        )
    }
}

impl Record for QuestionRecord {
    const TABLE: Table = Table::Question;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.prompt, context);
        self.options.iter_mut().for_each(|o| scrub_text(o, context));
        scrub_option(&mut self.answer, context);
        scrub_option(&mut self.kb_vagueness_reason, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        if self.progress_pct > 100 {
            return Err(FoundryDbError::InvalidInput(
                "progress_pct must be between 0 and 100".to_string(),
            ));
        }
        if let Some(at) = self.resolved_at {
            require_finite(&[at])?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSlot {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub slot_index: u32,
    pub dwarf_name: String,
    pub dwarf_role: String,
    pub tech_role: String,
    #[serde(default)]
    pub role: Option<SlotRole>,
    pub status: SlotStatus,
    pub current_task: Option<String>,
    pub pid: Option<u32>,
    pub heartbeat_at: Option<f64>,
    pub room: String,
    pub pos_x: i32,
    pub pos_y: i32,
    pub activity: String,
    pub mood: String,
    pub last_task: Option<String>,
    pub prs_merged: u32,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub cli: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub bubble: Option<String>,
    #[serde(default)]
    pub convo_log: Vec<String>,
    /// Since when it has had nothing to do.
    #[serde(default)]
    pub idle_since: Option<f64>,
    /// Set when it was despawned for idling; a slot the user dismissed has none.
    #[serde(default)]
    pub despawned_at: Option<f64>,
}

impl Record for AgentSlot {
    const TABLE: Table = Table::AgentSlot;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.activity, context);
        scrub_text(&mut self.mood, context);
        scrub_option(&mut self.bubble, context);
        self.convo_log
            .iter_mut()
            .for_each(|line| scrub_text(line, context));
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        if self.convo_log.len() > 200 {
            return Err(FoundryDbError::InvalidInput(
                "convo_log exceeds 200 entries".to_string(),
            ));
        }
        require_finite(&[
            self.heartbeat_at.unwrap_or(0.0),
            self.idle_since.unwrap_or(0.0),
            self.despawned_at.unwrap_or(0.0),
        ])
    }
}

pub const STAFFING_ID: &str = "main";

/// Counts changes to the roster, so two processes never act on the same state of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaffingRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub revision: u64,
}

impl Record for StaffingRecord {
    const TABLE: Table = Table::Staffing;
    record_id!();
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerRunRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub task: String,
    pub sprint: Option<String>,
    pub runner_type: RunnerType,
    pub external_run_id: Option<String>,
    pub status: String,
    pub tokens_used: u64,
    pub cost_usd: f64,
    pub log_path: Option<String>,
    /// Why a CI run failed (`CODE_DEFECT`, `RUNNER_INFRA`, `AUTH_OR_QUOTA`, `UNKNOWN`).
    #[serde(default)]
    pub failure_kind: Option<String>,
    /// Execution route (`claude`, `sdk`, `agy`).
    #[serde(default)]
    pub route: Option<String>,
    /// How `cost_usd` was obtained (`reported`, `estimated`, `plan`, `unknown`).
    #[serde(default)]
    pub cost_source: Option<String>,
}

impl Record for WorkerRunRecord {
    const TABLE: Table = Table::WorkerRun;
    record_id!();

    fn validate(&self) -> Result<(), FoundryDbError> {
        require_finite(&[self.cost_usd])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequestRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub task: Option<String>,
    pub provider: VcsProvider,
    pub pr_number: u64,
    pub url: String,
    pub head_branch: String,
    pub head_sha: String,
    pub ci_status: String,
    pub review_status: String,
    pub staging_status: String,
    pub state: PrState,
    /// Completed review rounds for the current head.
    #[serde(default)]
    pub review_rounds: u32,
    /// `None` until a review of the current head has finished.
    #[serde(default)]
    pub open_review_issues: Option<u32>,
    /// When the user chose to wait for CI before merging; cleared when CI
    /// finishes, the request closes, or the wait expires.
    #[serde(default)]
    pub waiting_ci_since: Option<f64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub merge_set: Option<String>,
    #[serde(default)]
    pub merge_order: Option<u32>,
    #[serde(default)]
    pub additions: u32,
    #[serde(default)]
    pub deletions: u32,
    #[serde(default)]
    pub diff_preview: Option<String>,
}

impl Record for PullRequestRecord {
    const TABLE: Table = Table::PullRequest;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.url, context);
        scrub_option(&mut self.title, context);
        scrub_option(&mut self.diff_preview, context);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbQueryCacheRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub query_hash: String,
    pub query_text: String,
    pub kb_fingerprint: String,
    pub resolution: KbResolution,
    pub answer: Option<String>,
    pub cited_paths: Vec<String>,
    pub created_at: f64,
    pub expires_at: f64,
}

impl Record for KbQueryCacheRecord {
    const TABLE: Table = Table::KbQueryCache;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.query_text, context);
        scrub_option(&mut self.answer, context);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentMessageRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    /// `None` means the orchestrator.
    pub from_slot: Option<u32>,
    pub to_slot: u32,
    pub sprint: Option<String>,
    pub task: Option<String>,
    pub kind: MessageKind,
    pub payload: Value,
    pub status: MessageStatus,
    pub created_at: f64,
}

impl Record for AgentMessageRecord {
    const TABLE: Table = Table::AgentMessage;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_json(&mut self.payload, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        if !self.payload.is_object() {
            return Err(FoundryDbError::InvalidInput(
                "message payload must be a JSON object".to_string(),
            ));
        }
        require_finite(&[self.created_at])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub at: f64,
    pub actor: Actor,
    pub action: String,
    pub subject: String,
    pub details: Value,
}

impl Record for AuditRecord {
    const TABLE: Table = Table::AuditLog;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.subject, context);
        scrub_json(&mut self.details, context);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenLedgerRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub run: Option<String>,
    pub task: Option<String>,
    pub sprint: Option<String>,
    pub slot: Option<u32>,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
    pub at: f64,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub cost_source: Option<String>,
    #[serde(default)]
    pub price_checked_on: Option<String>,
}

impl Record for TokenLedgerRecord {
    const TABLE: Table = Table::TokenLedger;
    record_id!();

    fn validate(&self) -> Result<(), FoundryDbError> {
        require_finite(&[self.cost_usd, self.at])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewCycleRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub task: String,
    pub pull_request: String,
    pub head_sha: String,
    pub round: u32,
    pub verdict: ReviewVerdict,
    pub blocking_issues: u32,
    pub summary: Option<String>,
    pub reviewer_slot: Option<u32>,
    pub at: f64,
}

impl Record for ReviewCycleRecord {
    const TABLE: Table = Table::ReviewCycle;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_option(&mut self.summary, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        require_finite(&[self.at])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeployRunRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub sprint: String,
    pub status: DeployStatus,
    pub workflow: Option<String>,
    pub external_run_id: Option<String>,
    pub health_url: Option<String>,
    pub http_status: Option<u16>,
    pub version: Option<String>,
    pub error_log: Option<String>,
    pub started_at: f64,
    pub finished_at: Option<f64>,
}

impl Record for DeployRunRecord {
    const TABLE: Table = Table::DeployRun;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_option(&mut self.health_url, context);
        scrub_option(&mut self.error_log, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        require_finite(&[self.started_at, self.finished_at.unwrap_or(0.0)])
    }
}

pub const MAX_IDEA_TITLE: usize = 200;
pub const MAX_IDEA_TEXT: usize = 8_000;
pub const MAX_COMMENT_TEXT: usize = 2_000;
pub const MAX_COMMENTS_PER_IDEA: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaComment {
    pub id: String,
    pub author: Actor,
    pub text: String,
    pub created_at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub title: String,
    pub text: String,
    pub status: IdeaStatus,
    pub feasibility_path: Option<String>,
    pub verdict: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    pub options: Vec<String>,
    pub chosen_option: Option<u32>,
    pub spec: Option<String>,
    #[serde(default)]
    pub sprint: Option<String>,
    #[serde(default)]
    pub task_ids: Vec<String>,
    #[serde(default)]
    pub comments: Vec<IdeaComment>,
    pub actor: Actor,
    pub created_at: f64,
}

impl Record for IdeaRecord {
    const TABLE: Table = Table::Idea;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.title, context);
        scrub_text(&mut self.text, context);
        self.options.iter_mut().for_each(|o| scrub_text(o, context));
        self.risks.iter_mut().for_each(|r| scrub_text(r, context));
        self.comments
            .iter_mut()
            .for_each(|c| scrub_text(&mut c.text, context));
        scrub_option(&mut self.verdict, context);
        scrub_option(&mut self.effort, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        require_finite(&[self.created_at])?;
        if self.title.chars().count() > MAX_IDEA_TITLE {
            return Err(FoundryDbError::InvalidInput(format!(
                "idea title exceeds {MAX_IDEA_TITLE} characters"
            )));
        }
        if self.text.chars().count() > MAX_IDEA_TEXT {
            return Err(FoundryDbError::InvalidInput(format!(
                "idea text exceeds {MAX_IDEA_TEXT} characters"
            )));
        }
        if self.comments.len() > MAX_COMMENTS_PER_IDEA {
            return Err(FoundryDbError::InvalidInput(format!(
                "idea exceeds {MAX_COMMENTS_PER_IDEA} comments"
            )));
        }
        for comment in &self.comments {
            require_finite(&[comment.created_at])?;
            if comment.text.chars().count() > MAX_COMMENT_TEXT {
                return Err(FoundryDbError::InvalidInput(format!(
                    "idea comment exceeds {MAX_COMMENT_TEXT} characters"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    SpecImpl,
    SpecTask,
    SpecIndex,
    Sprint,
    SprintDoc,
    KbNote,
    KbIndex,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocumentMediaType {
    #[serde(rename = "text/markdown")]
    Markdown,
    #[serde(rename = "text/html")]
    Html,
    #[serde(rename = "text/plain")]
    Plain,
    #[serde(rename = "application/json")]
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceAuthority {
    Files,
    Store,
}

fn validate_sha256_hex(hash: &str) -> Result<(), FoundryDbError> {
    if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(());
    }
    Err(FoundryDbError::InvalidInput(
        "content_hash must be a 64-character hex SHA-256 digest".to_string(),
    ))
}

fn validate_body_size(body: &str) -> Result<(), FoundryDbError> {
    if body.len() <= MAX_DOCUMENT_BYTES {
        return Ok(());
    }
    Err(FoundryDbError::InvalidInput(format!(
        "document body exceeds {MAX_DOCUMENT_BYTES} bytes"
    )))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub kind: DocumentKind,
    pub body: String,
    pub media_type: DocumentMediaType,
    pub content_hash: String,
    pub revision: u64,
    #[serde(default)]
    pub deleted: bool,
    pub meta: Value,
    pub updated_by: Actor,
    pub updated_at: f64,
}

impl Record for DocumentRecord {
    const TABLE: Table = Table::Document;
    record_id!();

    fn validate(&self) -> Result<(), FoundryDbError> {
        validate_body_size(&self.body)?;
        validate_sha256_hex(&self.content_hash)?;
        if self.revision < 1 {
            return Err(FoundryDbError::InvalidInput(
                "document revision must be at least 1".to_string(),
            ));
        }
        if !self.meta.is_object() {
            return Err(FoundryDbError::InvalidInput(
                "document meta must be a JSON object".to_string(),
            ));
        }
        require_finite(&[self.updated_at])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentRevisionRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub document: String,
    pub revision: u64,
    pub body: String,
    pub content_hash: String,
    #[serde(default)]
    pub deleted: bool,
    pub actor: Actor,
    pub at: f64,
}

impl Record for DocumentRevisionRecord {
    const TABLE: Table = Table::DocumentRevision;
    record_id!();

    fn validate(&self) -> Result<(), FoundryDbError> {
        validate_body_size(&self.body)?;
        validate_sha256_hex(&self.content_hash)?;
        if self.revision < 1 {
            return Err(FoundryDbError::InvalidInput(
                "document revision must be at least 1".to_string(),
            ));
        }
        require_finite(&[self.at])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceMetaRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub authority: WorkspaceAuthority,
    pub workspace_id: String,
    #[serde(default)]
    pub migrated_at: Option<f64>,
    #[serde(default)]
    pub migration: Option<Value>,
}

impl Record for WorkspaceMetaRecord {
    const TABLE: Table = Table::WorkspaceMeta;
    record_id!();

    fn validate(&self) -> Result<(), FoundryDbError> {
        if self.workspace_id.is_empty() {
            return Err(FoundryDbError::InvalidInput(
                "workspace_id must not be empty".to_string(),
            ));
        }
        if let Some(at) = self.migrated_at {
            require_finite(&[at])?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRecord {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub stack: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub ci_status: String,
    #[serde(default)]
    pub is_symlink: bool,
}

impl Record for RepoRecord {
    const TABLE: Table = Table::Repo;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_text(&mut self.name, context);
        scrub_text(&mut self.path, context);
        scrub_text(&mut self.stack, context);
        scrub_text(&mut self.branch, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        if self.name.trim().is_empty() {
            return Err(FoundryDbError::InvalidInput(
                "repo name must not be empty".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundryTuiState {
    #[serde(default, skip_serializing)]
    pub id: String,
    #[serde(default = "default_tab")]
    pub active_tab: String,
    #[serde(default = "default_scope")]
    pub repo_scope: String,
    #[serde(default)]
    pub selected_kind: Option<String>,
    #[serde(default)]
    pub selected_id: Option<String>,
    #[serde(default = "default_true")]
    pub running: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub show_bubbles: bool,
    #[serde(default = "default_true")]
    pub show_trails: bool,
    #[serde(default = "default_true")]
    pub show_packets: bool,
    #[serde(default = "default_true")]
    pub auto_assign: bool,
    #[serde(default)]
    pub focus_sprint: Option<String>,
    #[serde(default)]
    pub focus_spec: Option<String>,
    #[serde(default)]
    pub focus_task: Option<String>,
    #[serde(default)]
    pub last_room_event: Option<String>,
}

fn default_tab() -> String {
    "FORTRESS".to_string()
}

fn default_scope() -> String {
    "ALL".to_string()
}

fn default_theme() -> String {
    "foundry".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for FoundryTuiState {
    fn default() -> Self {
        Self {
            id: FOUNDRY_TUI_STATE_ID.to_string(),
            active_tab: default_tab(),
            repo_scope: default_scope(),
            selected_kind: Some("room".to_string()),
            selected_id: Some("FORGE".to_string()),
            running: true,
            theme: default_theme(),
            show_bubbles: true,
            show_trails: true,
            show_packets: true,
            auto_assign: true,
            focus_sprint: None,
            focus_spec: None,
            focus_task: None,
            last_room_event: None,
        }
    }
}

impl Record for FoundryTuiState {
    const TABLE: Table = Table::FoundryTuiState;
    record_id!();

    fn scrub(&mut self, context: &RedactContext) {
        scrub_option(&mut self.last_room_event, context);
    }

    fn validate(&self) -> Result<(), FoundryDbError> {
        if !FOUNDRY_TABS.contains(&self.active_tab.as_str()) {
            return Err(FoundryDbError::InvalidInput(format!(
                "invalid active_tab {:?}",
                self.active_tab
            )));
        }
        if !FOUNDRY_THEMES.contains(&self.theme.as_str()) {
            return Err(FoundryDbError::InvalidInput(format!(
                "invalid theme {:?}",
                self.theme
            )));
        }
        Ok(())
    }
}
