//! Runs one whole Foundry task with the user's own `agy`, on their own login.
//!
//! `agy`'s output is turned into the messages the Claude sidecar sends, so a run is driven,
//! stopped, counted and logged by the same code. Its login is never read or copied.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{AuditRecord, SlotRole};
use crate::foundry::store::repo::Repo;

use super::sidecar::output_schema;
use super::tree_guard::RunGuard;
use super::{AgentRunRequest, OutputKind, RunnerError};

/// What the driver is told instead of the source of an API key.
pub(super) const LOGIN: &str = "agy login";

/// How much `agy` may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgyPermissions {
    /// Edits inside the worktree and commands in `agy`'s sandbox.
    #[default]
    Sandboxed,
    /// `agy` decides itself. It was seen to overwrite files outside the worktree.
    Auto,
    /// Nothing is asked and nothing is sandboxed.
    Skip,
}

impl AgyPermissions {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sandboxed => "sandboxed",
            Self::Auto => "auto",
            Self::Skip => "skip",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Sandboxed, Self::Auto, Self::Skip]
            .into_iter()
            .find(|mode| mode.name() == name)
    }

    fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Sandboxed => &["--mode=accept-edits", "--sandbox"],
            Self::Auto => &["--mode=auto"],
            Self::Skip => &["--dangerously-skip-permissions"],
        }
    }
}

/// The id of the audit record that holds the user's confirmation of a mode.
pub fn confirmation_id(mode: AgyPermissions) -> String {
    format!("confirm:agy-permissions:{}", mode.name())
}

/// The mode for the next run: the one asked for if the user confirmed it, or else
/// [`AgyPermissions::Sandboxed`].
pub async fn allowed_permissions<D: FoundryDb>(
    repo: &Repo<D>,
    asked: AgyPermissions,
) -> Result<AgyPermissions, RunnerError> {
    if asked == AgyPermissions::Sandboxed
        || repo
            .get::<AuditRecord>(&confirmation_id(asked))
            .await?
            .is_some()
    {
        return Ok(asked);
    }
    Ok(AgyPermissions::Sandboxed)
}

/// Everything a run with `agy` needs besides its request.
#[derive(Debug, Clone)]
pub struct AgyLaunch {
    pub permissions: AgyPermissions,
    pub guard: RunGuard,
    pub git_dir: PathBuf,
}

impl AgyLaunch {
    /// Refuses what `agy` cannot be kept in check for.
    ///
    /// The planner works in the user's own checkout. `agy` runs an allowed script outside
    /// its sandbox, and its write rules miss a path in other letter case, so a planner could
    /// change a script and then run it (`docs/foundry-antigravity-probe.md`).
    pub(super) fn check(req: &AgentRunRequest) -> Result<(), RunnerError> {
        if req.role == SlotRole::Planner {
            return Err(RunnerError::Refused(
                "The planner cannot run on agy, which cannot keep it to the plan folders: set \
                 GEMINI_API_KEY, or a Claude model for the planner."
                    .into(),
            ));
        }
        if has_agent_hooks(&req.cwd) {
            return Err(RunnerError::Refused(
                "This repository has .agents/hooks.json, whose commands agy runs without \
                 asking. Remove it to use agy here."
                    .into(),
            ));
        }
        Ok(())
    }

    /// The arguments. The prompt is not in them: it goes to stdin.
    pub(super) fn args(&self, req: &AgentRunRequest) -> Vec<String> {
        let mut args: Vec<String> = [
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--no-server",
        ]
        .iter()
        .chain(self.permissions.flags())
        .map(ToString::to_string)
        .collect();
        let mut add = |name: &str, value: String| args.extend([name.to_string(), value]);
        add("--model", req.model.clone());
        add("--settings", self.settings(req).to_string());
        if let Some(schema) = output_schema(req.output) {
            add("--json-schema", with_decision(schema).to_string());
        }
        if let Some(session) = &req.resume {
            add("--conversation", session.clone());
        }
        args
    }

    /// Every strict setting is sent each time: one that is left out keeps the user's value.
    fn settings(&self, req: &AgentRunRequest) -> Value {
        let mut deny: Vec<String> = ["git push", "gh", "glab"]
            .iter()
            .map(|command| format!("command({command})"))
            .collect();
        let config = self
            .guard
            .factory_dir
            .join(crate::foundry::config::CONFIG_FILE);
        let mut closed = vec![self.git_dir.clone(), config, req.cwd.join(".agents")];
        if req.role == SlotRole::Reviewer {
            closed.push(req.cwd.clone());
        }
        deny.extend(
            closed
                .iter()
                .map(|path| format!("write_file({})", path.display())),
        );
        json!({
            "allowNonWorkspaceAccess": false,
            "toolPermission": "proceed-in-sandbox",
            "permissions": {"allow": [], "ask": [], "deny": deny},
        })
    }

    pub(super) fn input_line(req: &AgentRunRequest) -> Value {
        let mut prompt = req.prompt.clone();
        if req.output != OutputKind::Text {
            prompt.push_str(DECISION_NOTE);
        }
        json!({"event": "user", "message": {"content": prompt}})
    }
}

const DECISION_NOTE: &str = "\n\nIf you need a decision that only the user can make, stop and \
    fill `decision` in your final output: `severity` (CRITICAL, DESTRUCTIVE or ESCALATED), `prompt` \
    and 2 to 8 `options`. Otherwise leave it out.\n";

/// The output schema with room for a question to the user, because `agy` has no tool for one.
fn with_decision(mut schema: Value) -> Value {
    schema["properties"]["decision"] = json!({
        "type": "object",
        "required": ["severity", "prompt", "options"],
        "properties": {
            "severity": {"enum": ["CRITICAL", "DESTRUCTIVE", "ESCALATED"]},
            "prompt": {"type": "string"},
            "options": {"type": "array", "minItems": 2, "maxItems": 8, "items": {"type": "string"}}
        }
    });
    schema["required"] = json!([]);
    schema
}

fn has_agent_hooks(cwd: &Path) -> bool {
    let named = |dir: &Path, name: &str| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .find(|entry| entry.file_name().eq_ignore_ascii_case(name))
            .map(|entry| entry.path())
    };
    named(cwd, ".agents").is_some_and(|dir| named(&dir, "hooks.json").is_some())
}

/// What one line of `agy`'s output means for the run.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Said {
    /// A message as the Claude sidecar would send it.
    Message(Value),
    /// The run failed, with a code and what `agy` said.
    Failed(&'static str, String),
    /// A line for the run's log.
    Note(String),
}

/// Turns a line of `agy`'s output into what the driver handles.
///
/// Usage comes from the steps, because the result of a resumed run repeats the usage of
/// the runs before it.
pub(super) fn read_line(line: &Value) -> Vec<Said> {
    let step = &line["step_update"];
    match line["event"].as_str().unwrap_or_default() {
        "init" => vec![Said::Message(json!({
            "type": "system",
            "subtype": "init",
            "session_id": line["conversation_id"],
            "apiKeySource": LOGIN,
        }))],
        "step_update" => match (step["step_type"].as_str(), step["state"].as_str()) {
            (Some("agent_response"), Some("DONE")) => {
                vec![Said::Message(assistant(&step["usage"], json!([])))]
            }
            (Some("tool"), Some("ACTIVE")) => {
                let parameters = &step["tool_info"]["parameters"];
                let input = json!({
                    "command": parameters["CommandLine"],
                    "file_path": parameters["Path"],
                });
                let call = json!([{
                    "type": "tool_use", "name": step["tool_name"], "input": input,
                }]);
                vec![Said::Message(assistant(&Value::Null, call))]
            }
            _ => Vec::new(),
        },
        "result" => read_result(&line["result"]),
        _ => Vec::new(),
    }
}

fn assistant(usage: &Value, content: Value) -> Value {
    json!({"type": "assistant", "message": {"content": content, "usage": {
        "input_tokens": usage["input_tokens"],
        "output_tokens": usage["output_tokens"],
        "cache_read_input_tokens": usage["cache_read_tokens"],
    }}})
}

fn read_result(result: &Value) -> Vec<Said> {
    if result["status"] != "SUCCESS" {
        let why = result["error"].as_str().unwrap_or("agy gave no reason");
        return vec![Said::Failed(error_code(why), format!("agy: {why}"))];
    }
    let mut said = Vec::new();
    let blocked: Vec<&str> = result["denied_actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|action| action["display_name"].as_str())
        .collect();
    if !blocked.is_empty() {
        said.push(Said::Note(format!("agy blocked: {}", blocked.join(", "))));
    }
    let mut output = result["structured_output"].clone();
    let text = result["response"].as_str().unwrap_or_default();
    if !blocked.is_empty() && output.is_null() && text.trim().is_empty() {
        let why = "agy ended the run at an action it may not take without asking";
        said.push(Said::Failed("blocked_action", why.to_string()));
        return said;
    }
    let decision = output
        .as_object_mut()
        .and_then(|output| output.remove("decision"))
        .filter(|decision| !decision.is_null());
    said.push(Said::Message(match decision {
        Some(mut decision) if decision.is_object() => {
            decision["type"] = json!("tandem_decision");
            decision
        }
        _ => json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": text, "structured_output": output,
        }),
    }));
    said
}

fn error_code(why: &str) -> &'static str {
    let why = why.to_ascii_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|part| why.contains(part));
    if has(&["authentication"]) {
        "agy_signed_out"
    } else if has(&["quota", "resource_exhausted", "rate limit", "usage limit"]) {
        "agy_quota"
    } else if has(&["invalid model selection"]) {
        "agy_model"
    } else {
        "agent_error"
    }
}
