use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const KNOWN_PROVIDERS: &[&str] = &["claude", "agy", "opencode"];
pub const TITLE_MAX_LEN: usize = 120;
pub const TEXT_MAX_LEN: usize = 8000;
pub const OWNER_MAX_LEN: usize = 64;
pub const TARGET_RATIONALE_MAX_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetRecommendation {
    pub repo: String,
    pub rationale: String,
    pub by: Actor,
    pub ts: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdeaState {
    Inbox,
    Ideation,
    Planning,
    ReadyForDevelopment,
    Queued,
    InDevelopment,
    Review,
    Delivered,
    Cancelled,
}

impl IdeaState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Ideation => "Ideation",
            Self::Planning => "Planning",
            Self::ReadyForDevelopment => "Ready for development",
            Self::Queued => "Queued",
            Self::InDevelopment => "In development",
            Self::Review => "Review",
            Self::Delivered => "Delivered",
            Self::Cancelled => "Cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Delivered | Self::Cancelled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Orchestrator,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestratorRef {
    pub cli: String,
    pub model: String,
    #[serde(default)]
    pub conversation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub kind: String,
    pub version: u32,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub created: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeasibilityVerdict {
    Feasible,
    FeasibleWithRisks,
    Infeasible,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub artifact: ArtifactRef,
    pub workflow: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub missing_sections: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalGate {
    Feasibility,
    ReadyForDevelopment,
    ProtectedAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    pub gate: ApprovalGate,
    pub actor: Actor,
    pub via: String,
    pub at: f64,
    #[serde(default)]
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub max_duration_secs: Option<u64>,
    #[serde(default)]
    pub max_retries: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub name: String,
    pub agent: String,
    pub state: StageState,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub interrupted_attempts: u32,
    #[serde(default)]
    pub started: Option<f64>,
    #[serde(default)]
    pub finished: Option<f64>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub retry_hypothesis: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Pending,
    Queued,
    Running,
    Paused,
    Review,
    Succeeded,
    Delivered,
    Failed,
    Cancelled,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub idea: String,
    pub workflow: String,
    pub workflow_version: String,
    pub workflow_sha256: String,
    #[serde(default)]
    pub workflow_source: String,
    #[serde(default)]
    pub plan_sha256: String,
    #[serde(default)]
    pub deploy_requested: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub pause_reason: Option<String>,
    #[serde(default)]
    pub action_commands: Vec<String>,
    #[serde(default)]
    pub baseline_passed: Option<bool>,
    pub state: RunState,
    #[serde(default)]
    pub stages: Vec<Stage>,
    #[serde(default)]
    pub evidence: Vec<super::evidence::EvidenceItem>,
    #[serde(default)]
    pub prs: Vec<PrLink>,
    #[serde(default)]
    pub budget: Option<Budget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<super::telemetry::Cost>,
    pub created: f64,
    pub updated: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLink {
    pub repo: String,
    pub number: u64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Idea {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub text: String,
    pub state: IdeaState,
    pub owner: String,
    pub created: f64,
    pub updated: f64,
    #[serde(default)]
    pub risk: Option<Risk>,
    #[serde(default)]
    pub orchestrator: Option<OrchestratorRef>,
    #[serde(default)]
    pub feasibility: Option<ArtifactRef>,
    #[serde(default)]
    pub feasibility_verdict: Option<FeasibilityVerdict>,
    #[serde(default)]
    pub plan: Option<Plan>,
    #[serde(default)]
    pub plan_snapshot: Option<ArtifactRef>,
    #[serde(default)]
    pub ready_via: Option<String>,
    #[serde(default)]
    pub ready_at: Option<f64>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub runs: Vec<String>,
    #[serde(default)]
    pub prs: Vec<PrLink>,
    #[serde(default)]
    pub target_recommendation: Option<TargetRecommendation>,
    #[serde(default)]
    pub cancelled_from: Option<IdeaState>,
}

fn default_max_parallel_agents() -> usize {
    3
}

fn default_settings_version() -> u32 {
    super::settings::SETTINGS_VERSION
}

fn default_workflow() -> String {
    "default-delivery".to_string()
}

fn default_approval_grace_secs() -> u64 {
    30
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    pub as_of: String,
}

fn default_temperature() -> f64 {
    0.4
}

fn default_max_review_rounds() -> u32 {
    2
}

fn default_worker_cli() -> String {
    "auto".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelDecisionAction {
    Updated,
    Kept,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelDecision {
    pub chosen: String,
    pub available_signature: String,
    pub decided_at: f64,
    pub action: ModelDecisionAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactorySettings {
    #[serde(default = "default_settings_version")]
    pub version: u32,
    #[serde(default = "default_max_parallel_agents")]
    pub max_parallel_agents: usize,
    #[serde(default = "default_temperature")]
    pub default_temperature: f64,
    #[serde(default = "default_workflow")]
    pub default_workflow: String,
    #[serde(default = "default_max_review_rounds")]
    pub max_review_rounds: u32,
    #[serde(default)]
    pub default_budget: Budget,
    #[serde(default)]
    pub checks: BTreeMap<String, super::checks::ChecksConfig>,
    #[serde(default)]
    pub deploy_commands: BTreeMap<String, super::checks::DeployConfig>,
    #[serde(default = "super::routing::default_model_tiers")]
    pub model_tiers: BTreeMap<String, super::routing::ProviderModelTiers>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_decisions: BTreeMap<String, BTreeMap<String, ModelDecision>>,
    #[serde(default)]
    pub price_table: BTreeMap<String, ModelPrice>,
    #[serde(default = "default_approval_grace_secs")]
    pub approval_grace_secs: u64,
    #[serde(default = "default_worker_cli")]
    pub default_worker_cli: String,
    #[serde(default = "default_true")]
    pub orchestrator_may_choose: bool,
    #[serde(default)]
    pub allowed_tools: BTreeMap<String, Vec<super::workflow::schema::WorkflowTool>>,
    #[serde(default)]
    pub denied_tools: BTreeMap<String, Vec<super::workflow::schema::WorkflowTool>>,
    #[serde(default)]
    pub allowed_data_classes: BTreeMap<String, Vec<super::data_policy::DataClass>>,
    #[serde(default)]
    pub allowed_models: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub denied_path_patterns: Vec<String>,
    #[serde(default)]
    pub claude_auth_mode: super::sdk::auth::ClaudeAuthMode,
    #[serde(default = "default_claude_api_key_env")]
    pub claude_api_key_env: String,
    #[serde(default = "default_claude_api_key_keychain_service")]
    pub claude_api_key_keychain_service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging: Option<crate::foundry::orchestrator::staging::StagingConfig>,
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_claude_api_key_env() -> String {
    super::sdk::auth::DEFAULT_KEY_ENV.to_string()
}

fn default_claude_api_key_keychain_service() -> String {
    super::sdk::auth::DEFAULT_KEYCHAIN_SERVICE.to_string()
}

impl Default for FactorySettings {
    fn default() -> Self {
        Self {
            version: default_settings_version(),
            max_parallel_agents: default_max_parallel_agents(),
            default_temperature: default_temperature(),
            default_workflow: default_workflow(),
            max_review_rounds: default_max_review_rounds(),
            default_budget: Budget::default(),
            checks: BTreeMap::new(),
            deploy_commands: BTreeMap::new(),
            model_tiers: super::routing::default_model_tiers(),
            model_decisions: BTreeMap::new(),
            price_table: BTreeMap::new(),
            approval_grace_secs: default_approval_grace_secs(),
            default_worker_cli: default_worker_cli(),
            orchestrator_may_choose: true,
            allowed_tools: BTreeMap::new(),
            denied_tools: BTreeMap::new(),
            allowed_data_classes: BTreeMap::new(),
            allowed_models: BTreeMap::new(),
            denied_path_patterns: Vec::new(),
            claude_auth_mode: super::sdk::auth::ClaudeAuthMode::default(),
            claude_api_key_env: default_claude_api_key_env(),
            claude_api_key_keychain_service: default_claude_api_key_keychain_service(),
            staging: None,
            extra: BTreeMap::new(),
        }
    }
}

pub fn validate_title(title: &str) -> Result<String, ValidationError> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(ValidationError("title must not be empty".to_string()));
    }
    if trimmed.chars().count() > TITLE_MAX_LEN {
        return Err(ValidationError(format!(
            "title must be at most {TITLE_MAX_LEN} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ValidationError(
            "title must be a single line without control characters".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_text(text: &str) -> Result<String, ValidationError> {
    if text.chars().count() > TEXT_MAX_LEN {
        return Err(ValidationError(format!(
            "text must be at most {TEXT_MAX_LEN} characters"
        )));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(ValidationError(
            "text must not contain control characters other than newline and tab".to_string(),
        ));
    }
    Ok(text.to_string())
}

pub fn validate_owner(owner: &str) -> Result<String, ValidationError> {
    if owner.is_empty() || owner.len() > OWNER_MAX_LEN {
        return Err(ValidationError(format!(
            "owner must be 1 to {OWNER_MAX_LEN} characters"
        )));
    }
    if !owner
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ValidationError(
            "owner may only contain A-Z, a-z, 0-9, '.', '_', and '-'".to_string(),
        ));
    }
    Ok(owner.to_string())
}

pub fn validate_target_rationale(rationale: &str) -> Result<String, ValidationError> {
    let trimmed = rationale.trim();
    if trimmed.is_empty() {
        return Err(ValidationError(
            "target reason must not be empty".to_string(),
        ));
    }
    if trimmed.len() > TARGET_RATIONALE_MAX_BYTES {
        return Err(ValidationError(format!(
            "target reason exceeds {TARGET_RATIONALE_MAX_BYTES} byte limit"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ValidationError(
            "target reason contains disallowed control character".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_title_boundaries() {
        assert_eq!(validate_title("  a  ").unwrap(), "a");
        assert!(validate_title("").is_err());
        assert!(validate_title("a\nb").is_err());
        assert!(validate_title(&"a".repeat(TITLE_MAX_LEN)).is_ok());
        assert!(validate_title(&"a".repeat(TITLE_MAX_LEN + 1)).is_err());
    }

    #[test]
    fn test_validate_text_boundaries() {
        assert!(validate_text("ok\n\tok").is_ok());
        assert!(validate_text("bad\r").is_err());
        assert!(validate_text(&"a".repeat(TEXT_MAX_LEN)).is_ok());
        assert!(validate_text(&"a".repeat(TEXT_MAX_LEN + 1)).is_err());
    }

    #[test]
    fn test_validate_owner_boundaries() {
        assert!(validate_owner("u-1.a_b").is_ok());
        assert!(validate_owner("").is_err());
        assert!(validate_owner("a b").is_err());
        assert!(validate_owner(&"a".repeat(OWNER_MAX_LEN)).is_ok());
        assert!(validate_owner(&"a".repeat(OWNER_MAX_LEN + 1)).is_err());
    }
}
