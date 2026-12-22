//! The names the Foundry gives to branches, and the checks every id and ref
//! passes before it reaches a git argv.

pub use crate::factory::broker::git::is_foundry_branch;
use crate::foundry::orchestrator::state_machine::OrchestratorError;

const MAX_IDENT_LEN: usize = 32;
const MAX_SPRINT_LEN: usize = 48;
const MAX_REF_LEN: usize = 100;

fn ident_within(ident: &str, max: usize) -> Result<(), OrchestratorError> {
    let first = ident
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest = ident
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ident.len() > max || !first || !rest {
        return Err(OrchestratorError::InvalidId(ident.to_string()));
    }
    Ok(())
}

/// `^[a-z0-9][a-z0-9-]{0,31}$`
pub fn valid_ident(ident: &str) -> Result<(), OrchestratorError> {
    ident_within(ident, MAX_IDENT_LEN)
}

/// A branch or ref name that cannot be read as an option or leave the repository.
pub fn valid_ref(name: &str) -> Result<(), OrchestratorError> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-');
    let bad = name.is_empty()
        || name.len() > MAX_REF_LEN
        || name.starts_with(['-', '/', '.'])
        || name.ends_with(['/', '.'])
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || !name.chars().all(allowed);
    if bad {
        return Err(OrchestratorError::InvalidId(name.to_string()));
    }
    Ok(())
}

/// `foundry/sprint-<sprint>/<task>`, the branch a sprint task is coded on.
pub fn coding_branch(sprint: &str, task: &str) -> Result<String, OrchestratorError> {
    ident_within(sprint, MAX_SPRINT_LEN)?;
    valid_ident(task)?;
    if sprint.starts_with("hotfix-") {
        return Err(OrchestratorError::InvalidId(sprint.to_string()));
    }
    Ok(format!("foundry/sprint-{sprint}/{task}"))
}

/// `foundry/hotfix-<hotfix>/<task>`, the branch a hotfix task is coded on.
pub fn hotfix_branch(hotfix: &str, task: &str) -> Result<String, OrchestratorError> {
    valid_ident(hotfix)?;
    valid_ident(task)?;
    Ok(format!("foundry/hotfix-{hotfix}/{task}"))
}
