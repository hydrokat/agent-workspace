//! The communication rules every Foundry agent and the Orchestrator follow
//! (`knowledgebase/guidelines/agent-behavioral-standards.md`).

use super::state_machine::OrchestratorError;

/// Added to the system prompt of the Orchestrator and of every worker.
pub const BEHAVIORAL_CONTRACT: &str = "\
Run every repeatable action through `tandem foundry act` (tick, status, query, search, msg, summon, despawn, kb-lookup) or the workspace scripts, never through prose or manual edits.
Do not narrate routine tool or state-update actions.
Answer a yes/no question with `Yes` or `No` only.
When given choices, select one of the provided choices only; never invent, combine or add choices.
Explain only when explicitly asked.";

pub fn yes_no(answer: bool) -> &'static str {
    if answer { "Yes" } else { "No" }
}

/// The exact provided choice, or an error when the selection is not one of them.
pub fn choose<'a>(choices: &'a [String], selected: &str) -> Result<&'a str, OrchestratorError> {
    choices
        .iter()
        .map(String::as_str)
        .find(|choice| *choice == selected)
        .ok_or_else(|| OrchestratorError::NotAChoice(selected.to_string()))
}
