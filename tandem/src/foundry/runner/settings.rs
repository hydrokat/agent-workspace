//! What `.factory/config.toml` says about each agent run: the sign-in and the
//! role's model. It is read before every run, so a change applies to the next one.

use std::path::Path;

use super::agy::AgyPermissions;
use super::env::SignIn;
use super::provider::{Provider, provider_of};
use super::{AgentRunRequest, RunnerError};
use crate::factory::broker::terms::{AuthType, lookup};
use crate::foundry::config::{FactoryConfig, Seed};
use crate::foundry::store::models::AuditRecord;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// Whether the provider's terms make this sign-in the user's risk to accept.
pub fn needs_confirmation(sign_in: SignIn) -> bool {
    let auth = match sign_in {
        SignIn::ApiKey => AuthType::ApiKey,
        SignIn::Bedrock | SignIn::Vertex => AuthType::Cloud,
        SignIn::Subscription => AuthType::Subscription,
    };
    lookup("claude", auth).is_none_or(|row| row.verdict.needs_acknowledgement())
}

/// A setting that has no effect until the user types the confirmation in `/settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmation {
    SignIn(SignIn),
    AgyPermissions(AgyPermissions),
    AutoMerge,
}

impl Confirmation {
    /// The setting's key in the config file.
    pub fn setting(self) -> &'static str {
        match self {
            Self::SignIn(_) => "sign_in",
            Self::AgyPermissions(_) => "agy_permissions",
            Self::AutoMerge => "auto_merge",
        }
    }

    pub fn value(self) -> &'static str {
        match self {
            Self::SignIn(sign_in) => sign_in.name(),
            Self::AgyPermissions(mode) => mode.name(),
            Self::AutoMerge => "on",
        }
    }

    /// The id of the audit record that holds the user's confirmation.
    pub fn id(self) -> String {
        let setting = match self {
            Self::SignIn(_) => "sign-in",
            Self::AgyPermissions(_) => "agy-permissions",
            Self::AutoMerge => "auto-merge",
        };
        format!("confirm:{setting}:{}", self.value())
    }

    pub fn needed(self) -> bool {
        match self {
            Self::SignIn(sign_in) => needs_confirmation(sign_in),
            Self::AgyPermissions(mode) => mode != AgyPermissions::Sandboxed,
            Self::AutoMerge => true,
        }
    }

    /// Whether the setting may take effect.
    pub async fn holds<D: FoundryDb>(self, repo: &Repo<D>) -> Result<bool, FoundryDbError> {
        Ok(!self.needed() || repo.get::<AuditRecord>(&self.id()).await?.is_some())
    }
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
    if !Confirmation::SignIn(config.sign_in).holds(repo).await? {
        return Err(RunnerError::Refused(
            "Claude's terms do not allow this sign-in for agents. Confirm it in /settings, \
             or choose another."
                .to_string(),
        ));
    }
    req.sign_in = Some(config.sign_in);
    Ok(())
}
