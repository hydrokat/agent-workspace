//! What `.factory/config.toml` says about each agent run: the sign-in and the
//! role's model. It is read before every run, so a change applies to the next one.

use std::path::Path;

use super::env::SignIn;
use super::provider::{Provider, provider_of};
use super::{AgentRunRequest, RunnerError};
use crate::factory::broker::terms::{AuthType, lookup};
use crate::foundry::config::{FactoryConfig, Seed};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::AuditRecord;
use crate::foundry::store::repo::Repo;

/// Whether the provider's terms make this sign-in the user's risk to accept.
pub fn needs_confirmation(sign_in: SignIn) -> bool {
    let auth = match sign_in {
        SignIn::ApiKey => AuthType::ApiKey,
        SignIn::Bedrock | SignIn::Vertex => AuthType::Cloud,
        SignIn::Subscription => AuthType::Subscription,
    };
    lookup("claude", auth).is_none_or(|row| row.verdict.needs_acknowledgement())
}

/// The id of the audit record that holds the user's confirmation.
pub fn confirmation_id(sign_in: SignIn) -> String {
    format!("confirm:sign-in:{}", sign_in.name())
}

pub async fn confirmed<D: FoundryDb>(repo: &Repo<D>, sign_in: SignIn) -> Result<bool, RunnerError> {
    let record = repo.get::<AuditRecord>(&confirmation_id(sign_in)).await?;
    Ok(record.is_some())
}

/// Sets the run's model, and for Claude its sign-in, or refuses the run.
pub async fn apply_settings<D: FoundryDb>(
    repo: &Repo<D>,
    factory_dir: &Path,
    req: &mut AgentRunRequest,
) -> Result<(), RunnerError> {
    let config = FactoryConfig::load(factory_dir, &Seed::default())
        .map_err(|e| RunnerError::Refused(e.to_string()))?;
    if let Some(model) = config.models.for_role(req.role) {
        req.model = model.to_string();
    }
    if provider_of(&req.model) == Provider::Antigravity {
        req.sign_in = None;
        return Ok(());
    }
    if needs_confirmation(config.sign_in) && !confirmed(repo, config.sign_in).await? {
        return Err(RunnerError::Refused(
            "Claude's terms do not allow this sign-in for agents. Confirm it in /settings, \
             or choose another."
                .to_string(),
        ));
    }
    req.sign_in = Some(config.sign_in);
    Ok(())
}
