//! What each role's agent may do, decided by the host for every tool call the SDK
//! asks about.
//!
//! The sidecar also denies forge commands and checks writes, and the agent never holds
//! forge credentials; this policy is the host's own check on top of both.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::AgentRunRequest;
use crate::foundry::store::models::SlotRole;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

/// Tools that read only, which every role may use.
pub const READ_ONLY_TOOLS: &[&str] = &["Read", "Glob", "Grep", "LS", "TodoWrite"];
/// The tool an agent calls to hand a decision to the user.
pub const DECISION_TOOL: &str = "mcp__foundry__foundry_decision";
const WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];
/// Directories and files an agent may never write, even inside a write root.
const PROTECTED_DIRS: &[&str] = &[".claude", ".git", ".factory"];
const PROTECTED_FILES: &[&str] = &[".mcp.json"];
const FORGE_PROGRAMS: &[&str] = &["gh", "glab"];
const FORGE_GIT_COMMANDS: &[&str] = &["push", "remote", "send-email", "credential"];
const PREFIXES: &[&str] = &[
    "sudo", "env", "command", "exec", "nohup", "time", "xargs", "nice", "timeout", "builtin",
];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];
const ROOT_LIKE: &[&str] = &[
    ".", "./", "..", "../", "/", "~", "~/", "*", "./*", "/*", "$HOME", "${HOME}",
];
const MAX_DEPTH: usize = 4;

#[derive(Debug, Clone)]
pub struct RolePolicy {
    role: SlotRole,
    tree: PathBuf,
    write_roots: Vec<PathBuf>,
    commands: Vec<PathBuf>,
}

impl RolePolicy {
    pub fn for_request(req: &AgentRunRequest) -> Self {
        let mut policy = Self::new(req.role, req.cwd.clone(), req.write_roots.clone());
        policy.commands = req
            .allowed_commands
            .iter()
            .map(|script| normalize(&req.cwd.join(script)))
            .collect();
        policy
    }

    pub fn new(role: SlotRole, tree: PathBuf, write_roots: Vec<PathBuf>) -> Self {
        let write_roots = write_roots
            .iter()
            .map(|root| real(&normalize(root)))
            .collect();
        Self {
            role,
            tree,
            write_roots,
            commands: Vec::new(),
        }
    }

    pub fn decide(&self, tool: &str, input: &Value) -> Decision {
        if READ_ONLY_TOOLS.contains(&tool) || tool == DECISION_TOOL {
            return Decision::Allow;
        }
        if WRITE_TOOLS.contains(&tool) {
            return self.decide_write(tool, input);
        }
        if tool == "Bash" {
            if self.role == SlotRole::Planner {
                return match input.get("command").and_then(Value::as_str) {
                    Some(command) => self.decide_planner_command(command),
                    None => deny("Bash needs a command"),
                };
            }
            return match input.get("command").and_then(Value::as_str) {
                Some(command) => match check_command(command, 0) {
                    Ok(()) => Decision::Allow,
                    Err(reason) => Decision::Deny(reason),
                },
                None => deny("Bash needs a command"),
            };
        }
        deny(&format!("{tool} is not allowed for Foundry agents"))
    }

    fn decide_write(&self, tool: &str, input: &Value) -> Decision {
        if self.role == SlotRole::Reviewer {
            return deny("reviewers do not change files");
        }
        let field = if tool == "NotebookEdit" {
            "notebook_path"
        } else {
            "file_path"
        };
        let Some(path) = input.get(field).and_then(Value::as_str) else {
            return deny(&format!("{tool} needs {field}"));
        };
        let target = real(&normalize(&self.tree.join(path)));
        let Some(root) = self
            .write_roots
            .iter()
            .find(|root| target.starts_with(root))
        else {
            return deny(&format!("{path} is outside the paths this run may write"));
        };
        let rel = target.strip_prefix(root).unwrap_or(&target);
        // Ignoring case, as macOS and Windows file systems do.
        let protected = rel.components().any(
            |c| matches!(c, Component::Normal(name) if PROTECTED_DIRS.iter().any(|d| name.eq_ignore_ascii_case(d))),
        ) || rel
            .file_name()
            .is_some_and(|name| PROTECTED_FILES.iter().any(|f| name.eq_ignore_ascii_case(f)));
        if protected {
            return deny(&format!("{path} is protected: agents may not change it"));
        }
        Decision::Allow
    }
}

impl RolePolicy {
    /// A planner may run only one of its skill scripts, through `SCRIPT_RUNNERS`, as a
    /// single command with no expansion, redirection or chaining.
    fn decide_planner_command(&self, command: &str) -> Decision {
        if self.commands.is_empty() {
            return deny("planners do not run commands");
        }
        if command
            .chars()
            .any(|c| PLANNER_FORBIDDEN.contains(&c) || (c.is_control() && c != '\t'))
        {
            return deny("a planner command must be one plain command");
        }
        let commands = simple_commands(command);
        let [words] = commands.as_slice() else {
            return deny("a planner command must be one plain command");
        };
        let allowed = match words.as_slice() {
            [runner, script, ..] if SCRIPT_RUNNERS.contains(&runner.as_str()) => {
                !script.starts_with('-')
                    && self.commands.contains(&normalize(&self.tree.join(script)))
            }
            _ => false,
        };
        if allowed {
            Decision::Allow
        } else {
            deny("planners run only the spec, sprint and locate scripts")
        }
    }
}

const SCRIPT_RUNNERS: &[&str] = &["python3", "python"];
const PLANNER_FORBIDDEN: &[char] = &[
    ';', '&', '|', '(', ')', '`', '{', '}', '$', '<', '>', '*', '?', '[', ']', '~', '!',
];

fn deny(reason: &str) -> Decision {
    Decision::Deny(reason.to_string())
}

/// Removes `.` and `..` without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Resolves symlinks in the longest part of `path` that exists.
fn real(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    loop {
        if let Ok(resolved) = existing.canonicalize() {
            return rest.iter().rev().fold(resolved, |acc, part| acc.join(part));
        }
        match (
            existing.file_name().map(ToOwned::to_owned),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Splits a shell command into simple commands: on `;`, `&`, `|`, newlines, and the
/// edges of `$( )`, backticks and parentheses, so a forge command hidden in a
/// substitution is still found.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;
    let end_word = |word: &mut String, words: &mut Vec<String>, in_word: &mut bool| {
        if *in_word {
            words.push(std::mem::take(word));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            } else {
                word.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_word = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    word.push(next);
                    in_word = true;
                }
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' | '{' | '}' => {
                end_word(&mut word, &mut words, &mut in_word);
                if !words.is_empty() {
                    commands.push(std::mem::take(&mut words));
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                end_word(&mut word, &mut words, &mut in_word);
                if !words.is_empty() {
                    commands.push(std::mem::take(&mut words));
                }
            }
            c if c.is_whitespace() => end_word(&mut word, &mut words, &mut in_word),
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    end_word(&mut word, &mut words, &mut in_word);
    if !words.is_empty() {
        commands.push(words);
    }
    commands
}

fn program_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn check_command(command: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("the command nests shells too deeply to check".into());
    }
    for words in simple_commands(command) {
        check_simple(&words, depth)?;
    }
    Ok(())
}

fn check_simple(words: &[String], depth: usize) -> Result<(), String> {
    let mut rest = words;
    let mut prefixed = false;
    while let Some(first) = rest.first() {
        let name = program_name(first);
        if PREFIXES.contains(&name) || (prefixed && first.starts_with('-')) {
            prefixed = true;
            rest = &rest[1..];
        } else if is_assignment(first) {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    // A prefix's own options can hide where the real program starts, so any forge
    // program after a prefix counts.
    if prefixed {
        if let Some(word) = rest
            .iter()
            .find(|w| FORGE_PROGRAMS.contains(&program_name(w)))
        {
            return Err(format!(
                "{} is run by the Foundry host, never by an agent",
                program_name(word)
            ));
        }
        if let Some(pos) = rest.iter().position(|w| program_name(w) == "git") {
            check_git(&rest[pos + 1..])?;
        }
    }
    let Some(first) = rest.first() else {
        return Ok(());
    };
    let program = program_name(first);
    let args = &rest[1..];
    if FORGE_PROGRAMS.contains(&program) {
        return Err(format!(
            "{program} is run by the Foundry host, never by an agent"
        ));
    }
    if program == "git" {
        return check_git(args);
    }
    if program == "rm" {
        return check_rm(args);
    }
    if SHELLS.contains(&program)
        && let Some(pos) = args
            .iter()
            .position(|a| a.starts_with('-') && a.contains('c'))
        && let Some(script) = args.get(pos + 1)
    {
        return check_command(script, depth + 1);
    }
    if program == "eval" {
        return check_command(&args.join(" "), depth + 1);
    }
    if let Some(pos) = args.iter().position(|a| a == "-exec" || a == "-execdir") {
        return check_simple(&args[pos + 1..], depth + 1);
    }
    Ok(())
}

fn check_git(args: &[String]) -> Result<(), String> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if matches!(
            arg,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            if arg == "-c" && args.get(i + 1).is_some_and(|kv| forge_config_key(kv)) {
                return Err("agents may not change git's credentials or remotes".into());
            }
            i += 2;
        } else if arg.starts_with('-') {
            i += 1;
        } else {
            break;
        }
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return Ok(());
    };
    if FORGE_GIT_COMMANDS.contains(&sub) {
        return Err(format!(
            "git {sub} is run by the Foundry host, never by an agent"
        ));
    }
    if sub == "config" {
        let reads = args[i + 1..].iter().any(|a| {
            matches!(
                a.as_str(),
                "--get" | "--get-all" | "--list" | "-l" | "--get-regexp"
            )
        });
        if !reads {
            return Err("agents may read git config but not change it".into());
        }
    }
    Ok(())
}

fn forge_config_key(kv: &str) -> bool {
    let key = kv.split('=').next().unwrap_or(kv).to_ascii_lowercase();
    key.starts_with("credential")
        || key.starts_with("remote.")
        || key.starts_with("url.")
        || key == "core.sshcommand"
        || key == "core.hookspath"
}

fn check_rm(args: &[String]) -> Result<(), String> {
    let recursive = args.iter().any(|a| {
        a == "--recursive"
            || (a.starts_with('-') && !a.starts_with("--") && (a.contains('r') || a.contains('R')))
    });
    if !recursive {
        return Ok(());
    }
    let targets = args.iter().filter(|a| !a.starts_with('-'));
    for target in targets {
        let trimmed = target.trim_end_matches('/');
        if ROOT_LIKE.contains(&target.as_str())
            || trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || target.starts_with("../")
            || target.starts_with('~')
            || target.starts_with('$')
            || target.starts_with('/')
        {
            return Err(format!(
                "rm -r {target} would delete far more than the task's files"
            ));
        }
    }
    Ok(())
}
