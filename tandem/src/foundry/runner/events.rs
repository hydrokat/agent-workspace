//! The events a run streams back, in the handover's NDJSON shapes, and the structured
//! outputs runs hand back.

use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::foundry::store::models::QuestionSeverity;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunnerEvent {
    Heartbeat {
        activity: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        /// Cache reads and cache writes together.
        cache_tokens: u64,
        cost_usd: f64,
    },
    DecisionRequired {
        severity: QuestionSeverity,
        prompt: String,
        options: Vec<String>,
    },
    ReviewResult {
        approved: bool,
        findings: Vec<Finding>,
    },
    Completed {
        summary: String,
        files_changed: Vec<String>,
    },
}

impl RunnerEvent {
    /// Heartbeats may be dropped when the consumer is slow; nothing else may.
    pub fn droppable(&self) -> bool {
        matches!(self, Self::Heartbeat { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub severity: FindingSeverity,
    pub blocking: bool,
    pub comment: String,
}

pub const MAX_SUMMARY_CHARS: usize = 8_000;
pub const MAX_FILES: usize = 1_000;
pub const MAX_FINDINGS: usize = 200;
pub const MAX_COMMENT_CHARS: usize = 4_000;
const MAX_PATH_CHARS: usize = 1_024;

/// A completion run's structured output.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionOutput {
    pub summary: String,
    pub files_changed: Vec<String>,
}

/// A review run's structured output.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewOutput {
    pub approved: bool,
    pub findings: Vec<Finding>,
}

/// A path the agent reports: relative to its worktree and staying inside it.
pub fn contained_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_CHARS
        && !path.contains('\0')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

impl CompletionOutput {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let output: Self = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if output.summary.trim().is_empty() || output.summary.chars().count() > MAX_SUMMARY_CHARS {
            return Err(format!(
                "summary must be 1 to {MAX_SUMMARY_CHARS} characters"
            ));
        }
        if output.files_changed.len() > MAX_FILES {
            return Err(format!("at most {MAX_FILES} changed files"));
        }
        if let Some(bad) = output.files_changed.iter().find(|p| !contained_relative(p)) {
            return Err(format!("{bad:?} is not a path inside the worktree"));
        }
        Ok(output)
    }
}

impl ReviewOutput {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let output: Self = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if output.findings.len() > MAX_FINDINGS {
            return Err(format!("at most {MAX_FINDINGS} findings"));
        }
        for finding in &output.findings {
            if !contained_relative(&finding.file) {
                return Err(format!(
                    "{:?} is not a path inside the worktree",
                    finding.file
                ));
            }
            if finding.comment.chars().count() > MAX_COMMENT_CHARS {
                return Err(format!(
                    "a finding comment is over {MAX_COMMENT_CHARS} characters"
                ));
            }
        }
        Ok(output)
    }
}

/// The JSON schema the sidecar asks the SDK to fill for a completion.
pub fn completion_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "files_changed"],
        "properties": {
            "summary": {"type": "string", "minLength": 1, "maxLength": MAX_SUMMARY_CHARS},
            "files_changed": {
                "type": "array",
                "maxItems": MAX_FILES,
                "items": {"type": "string", "description": "A path relative to the worktree"}
            }
        }
    })
}

/// The JSON schema the sidecar asks the SDK to fill for a review.
pub fn review_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["approved", "findings"],
        "properties": {
            "approved": {"type": "boolean"},
            "findings": {
                "type": "array",
                "maxItems": MAX_FINDINGS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["file", "severity", "blocking", "comment"],
                    "properties": {
                        "file": {"type": "string"},
                        "line": {"type": "integer", "minimum": 1},
                        "severity": {"enum": ["critical", "high", "medium", "low", "info"]},
                        "blocking": {"type": "boolean"},
                        "comment": {"type": "string", "maxLength": MAX_COMMENT_CHARS}
                    }
                }
            }
        }
    })
}
