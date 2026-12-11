//! Routes the CLI's `can_use_tool` requests to the user. Everything that is not on the
//! short pre-approved list waits for a user's decision.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::factory::model::{Actor, ActorKind};

use super::session::PermissionReply;

pub const MAX_PENDING: usize = 32;
const MAX_SUMMARY_CHARS: usize = 4000;
const PATH_KEYS: [&str; 3] = ["file_path", "notebook_path", "path"];
const READ_TOOLS: [&str; 5] = ["Read", "Glob", "Grep", "LS", "NotebookRead"];
const WRITE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
/// Writing here could change what runs unprompted, so "always" never covers it.
const PROTECTED_NAMES: [&str; 5] = [
    ".agents",
    ".claude",
    ".agent-workspace",
    ".git",
    ".mcp.json",
];
const ALLOWED_SCRIPTS: [&str; 8] = [
    ".agents/skills/factory-orchestrator/scripts/factory.py",
    ".agents/skills/agent-coordination/scripts/coord.py",
    ".agents/skills/spec-planner/scripts/specs.py",
    ".agents/skills/explain/scripts/locate.py",
    ".claude/skills/factory-orchestrator/scripts/factory.py",
    ".claude/skills/agent-coordination/scripts/coord.py",
    ".claude/skills/spec-planner/scripts/specs.py",
    ".claude/skills/explain/scripts/locate.py",
];
/// Subcommands of the scripts above that destroy files or speak for the user.
const PROMPTED_WORDS: [&str; 3] = ["prune", "answer", "login"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    AllowOnce,
    AllowAlways,
    Deny,
}

impl Decision {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowAlways => "allow_always",
            Self::Deny => "deny",
        }
    }
}

/// `tui:<name>` or `web:<name>`: the only actors that may answer a request.
pub fn is_user_actor_id(id: &str) -> bool {
    id.strip_prefix("tui:")
        .or_else(|| id.strip_prefix("web:"))
        .is_some_and(|name| {
            (1..=64).contains(&name.len())
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._@-".contains(c))
        })
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionRequest {
    /// Single-use id a decision must name.
    pub request_id: String,
    pub cli_request_id: String,
    pub tool: String,
    pub input_summary: String,
    pub input_digest: String,
    input: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Intake {
    Allow {
        reply: PermissionReply,
        reason: &'static str,
    },
    Deny(PermissionReply),
    Ask(PermissionRequest),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PermissionError {
    #[error("no pending permission request with that id")]
    UnknownRequest,
    #[error("only a user may decide a permission request")]
    NotAUser,
}

pub struct PermissionBroker {
    workspace: PathBuf,
    roots: Vec<PathBuf>,
    pending: VecDeque<PermissionRequest>,
    always: HashSet<String>,
}

impl PermissionBroker {
    /// `workspace` must be canonical. Linked codebases are part of the project, so their
    /// targets are snapshotted here as additional roots.
    pub fn new(workspace: &Path) -> Self {
        let linked = fs::read_dir(workspace.join("codebase-symlinks"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|e| e.path().canonicalize().ok());
        Self {
            workspace: workspace.to_path_buf(),
            roots: std::iter::once(workspace.to_path_buf())
                .chain(linked)
                .collect(),
            pending: VecDeque::new(),
            always: HashSet::new(),
        }
    }

    pub fn intake(&mut self, cli_request_id: &str, tool: &str, input: Value) -> Intake {
        if let Some((input, reason)) = self.pre_approved(tool, &input) {
            return Intake::Allow {
                reply: PermissionReply::Allow { input },
                reason,
            };
        }
        if self.pending.len() >= MAX_PENDING {
            return Intake::Deny(PermissionReply::Deny {
                message: "too many permission requests are already waiting".to_string(),
            });
        }
        let raw = input.to_string();
        let request = PermissionRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            cli_request_id: cli_request_id.to_string(),
            tool: tool.to_string(),
            input_summary: summarize(tool, &input),
            input_digest: format!("{:x}", Sha256::new().chain_update(&raw).finalize()),
            input,
        };
        self.pending.push_back(request.clone());
        Intake::Ask(request)
    }

    pub fn current(&self) -> Option<&PermissionRequest> {
        self.pending.front()
    }

    pub fn decide(
        &mut self,
        request_id: &str,
        decision: Decision,
        actor: &Actor,
    ) -> Result<(PermissionRequest, PermissionReply), PermissionError> {
        if actor.kind != ActorKind::User || !is_user_actor_id(&actor.id) {
            return Err(PermissionError::NotAUser);
        }
        let at = self
            .pending
            .iter()
            .position(|p| p.request_id == request_id)
            .ok_or(PermissionError::UnknownRequest)?;
        let request = self
            .pending
            .remove(at)
            .ok_or(PermissionError::UnknownRequest)?;
        let reply = match decision {
            Decision::Deny => PermissionReply::Deny {
                message: "The user denied this tool use".to_string(),
            },
            Decision::AllowOnce | Decision::AllowAlways => {
                if decision == Decision::AllowAlways {
                    self.always
                        .insert(always_key(&request.tool, &request.input));
                }
                PermissionReply::Allow {
                    input: request.input.clone(),
                }
            }
        };
        Ok((request, reply))
    }

    pub fn cancel(&mut self, cli_request_id: &str) -> Option<PermissionRequest> {
        let at = self
            .pending
            .iter()
            .position(|p| p.cli_request_id == cli_request_id)?;
        self.pending.remove(at)
    }

    pub fn take_all(&mut self) -> Vec<PermissionRequest> {
        self.pending.drain(..).collect()
    }

    fn pre_approved(&self, tool: &str, input: &Value) -> Option<(Value, &'static str)> {
        if READ_TOOLS.contains(&tool) && self.reads_inside(tool, input) {
            return Some((input.clone(), "read-only"));
        }
        if tool == "Bash"
            && let Some(command) = self.listed_command(input)
        {
            let mut rewritten = input.clone();
            rewritten["command"] = Value::String(command);
            return Some((rewritten, "list"));
        }
        let covered = !unsandboxed(input)
            && self.always.contains(&always_key(tool, input))
            && (!WRITE_TOOLS.contains(&tool) || self.writes_unprotected(input));
        covered.then(|| (input.clone(), "always"))
    }

    fn reads_inside(&self, tool: &str, input: &Value) -> bool {
        let escapes = |p: &str| p.starts_with('/') || p.starts_with('~') || p.contains("..");
        if tool == "Glob"
            && input
                .get("pattern")
                .and_then(Value::as_str)
                .is_none_or(escapes)
        {
            return false;
        }
        let mut paths = path_arguments(input).peekable();
        if paths.peek().is_none() {
            return !matches!(tool, "Read" | "NotebookRead");
        }
        paths.all(|path| path.as_str().is_some_and(|p| self.resolve(p).is_some()))
    }

    fn writes_unprotected(&self, input: &Value) -> bool {
        let unprotected = |path: PathBuf| {
            !path.components().any(|c| {
                PROTECTED_NAMES
                    .iter()
                    .any(|name| c.as_os_str().eq_ignore_ascii_case(name))
            })
        };
        let mut paths = path_arguments(input).peekable();
        paths.peek().is_some()
            && paths.all(|path| {
                path.as_str()
                    .and_then(|p| self.resolve(p))
                    .is_some_and(unprotected)
            })
    }

    /// The real location of `raw` if it stays inside a root, even when it does not exist yet.
    fn resolve(&self, raw: &str) -> Option<PathBuf> {
        let path = self.workspace.join(raw);
        if path.components().any(|c| c == Component::ParentDir) {
            return None;
        }
        let existing = path.ancestors().find(|a| a.symlink_metadata().is_ok())?;
        let resolved = existing
            .canonicalize()
            .ok()?
            .join(path.strip_prefix(existing).ok()?);
        self.roots
            .iter()
            .any(|r| resolved.starts_with(r))
            .then_some(resolved)
    }

    /// The scripts read the files they are given, so any argument that could name one
    /// outside the project needs the user.
    fn argument_stays_inside(&self, word: &str) -> bool {
        let value = match word.split_once('=') {
            Some((flag, value)) if flag.starts_with('-') => value,
            _ => word,
        };
        !value.starts_with(['~', '=']) && self.resolve(value).is_some()
    }

    /// A pre-approved helper script call, rewritten to its absolute path so a changed
    /// shell directory cannot swap the script.
    fn listed_command(&self, input: &Value) -> Option<String> {
        if unsandboxed(input) {
            return None;
        }
        let command = input.get("command")?.as_str()?.trim();
        let words = plain_words(command)?;
        if words.len() < 2
            || words[0] != "python3"
            || words.iter().any(|w| PROMPTED_WORDS.contains(&w.as_str()))
        {
            return None;
        }
        let script = ALLOWED_SCRIPTS.iter().find(|s| words[1] == **s)?;
        if !words[2..].iter().all(|w| self.argument_stays_inside(w)) {
            return None;
        }
        let rest = command
            .strip_prefix("python3")?
            .trim_start()
            .strip_prefix(script)?;
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return None;
        }
        let absolute = self.workspace.join(script);
        let absolute = absolute.to_str().filter(|p| !p.contains('\''))?;
        Some(format!("{} '{absolute}'{rest}", words[0]))
    }
}

fn always_key(tool: &str, input: &Value) -> String {
    match input.get("command").and_then(Value::as_str) {
        Some(command) => format!("{tool}\0{command}"),
        None => tool.to_string(),
    }
}

/// Splits a command only if it is one program with literal arguments: no operators,
/// redirects, substitutions, wildcards, or escapes.
fn plain_words(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    for c in command.chars() {
        if c.is_control() && c != '\t' {
            return None;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if matches!(c, '$' | '`' | '\\') => return None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c == ' ' || c == '\t' => words.extend(word.take()),
            None if ";&|<>`$(){}*?[\\".contains(c) => return None,
            None => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

fn path_arguments(input: &Value) -> impl Iterator<Item = &Value> {
    PATH_KEYS.iter().filter_map(|k| input.get(*k))
}

fn unsandboxed(input: &Value) -> bool {
    input.get("dangerouslyDisableSandbox") == Some(&Value::Bool(true))
}

/// What the user is asked to approve. Only tools whose one argument says it all are
/// shortened to that argument.
fn summarize(tool: &str, input: &Value) -> String {
    let keys: &[&str] = match tool {
        "Bash" => &["command"],
        "WebFetch" => &["url"],
        "Read" | "NotebookRead" => &PATH_KEYS,
        _ if WRITE_TOOLS.contains(&tool) => &PATH_KEYS,
        _ => &[],
    };
    let mut full = keys
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_str))
        .map_or_else(|| input.to_string(), str::to_string);
    if unsandboxed(input) {
        full = format!("[sandbox disabled]\n{full}");
    }
    let total = full.chars().count();
    if total <= MAX_SUMMARY_CHARS {
        return full;
    }
    let head: String = full.chars().take(MAX_SUMMARY_CHARS).collect();
    format!(
        "{head}\n… {} more characters not shown",
        total - MAX_SUMMARY_CHARS
    )
}
