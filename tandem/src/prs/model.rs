use clap::ValueEnum;
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const EMPTY_MESSAGE: &str =
    "Your repository does not have PRs or your CLI is not yet configured.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum StateFilter {
    Open,
    Closed,
}

impl StateFilter {
    pub fn toggled(self) -> Self {
        match self {
            StateFilter::Open => StateFilter::Closed,
            StateFilter::Closed => StateFilter::Open,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VcsProvider {
    #[default]
    #[serde(rename = "github")]
    GitHub,
    #[serde(rename = "gitlab")]
    GitLab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiStatus {
    Pending,
    Running,
    Passed,
    Failed,
    Canceled,
    Manual,
}

/// Why a CI run failed, which decides whether an agent or a person acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiFailureKind {
    CodeDefect,
    RunnerInfra,
    AuthOrQuota,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRunItem {
    pub provider: VcsProvider,
    pub external_run_id: String,
    pub branch: String,
    pub head_sha: Option<String>,
    pub status: CiStatus,
    pub conclusion: Option<String>,
    pub failure: Option<CiFailureKind>,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksSummary {
    pub passed: u32,
    pub total: u32,
    pub failing: u32,
    pub pending: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrItem {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub state: PrState,
    pub is_draft: bool,
    pub url: String,
    pub created_at: String,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub checks: ChecksSummary,
    #[serde(default)]
    pub provider: VcsProvider,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub head_branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoStatus {
    Ok,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPrs {
    pub name: String,
    pub status: RepoStatus,
    pub reason: Option<String>,
    pub prs: Vec<PrItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrListResult {
    pub schema: u32,
    pub state: StateFilter,
    pub empty_message: String,
    pub repos: Vec<RepoPrs>,
}

impl PrListResult {
    pub fn new(state: StateFilter, repos: Vec<RepoPrs>) -> Self {
        Self {
            schema: SCHEMA_VERSION,
            state,
            empty_message: EMPTY_MESSAGE.to_string(),
            repos,
        }
    }
}
