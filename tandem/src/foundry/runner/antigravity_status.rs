//! What `/settings` says about Antigravity: what is missing, or how the next run of a
//! Gemini role starts and why.

use crate::antigravity_setup::Status;
use crate::foundry::config::RoleModels;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::AuditRecord;
use crate::foundry::store::repo::Repo;

use super::RunnerError;
use super::gemini_key::KeySource;
use super::provider::{
    AgyStatus, Antigravity, KEY_CHANGED, KEY_REJECTED, Provider, provider_of, uses_antigravity,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityStatus {
    pub text: String,
    pub key: KeySource,
    /// Whether an install is running, so the text will change by itself.
    pub installing: bool,
}

pub async fn antigravity_status<D: FoundryDb>(
    antigravity: &Antigravity,
    repo: &Repo<D>,
    models: &RoleModels,
) -> Result<AntigravityStatus, RunnerError> {
    let antigravity = antigravity.with_saved_key().await;
    let key = antigravity.key_source();
    let (text, installing) = describe(&antigravity, repo, models, key).await?;
    Ok(AntigravityStatus {
        text,
        key,
        installing,
    })
}

async fn describe<D: FoundryDb>(
    antigravity: &Antigravity,
    repo: &Repo<D>,
    models: &RoleModels,
    key: KeySource,
) -> Result<(String, bool), RunnerError> {
    if !uses_antigravity(models) {
        return Ok(("not used".into(), false));
    }
    let install = match &antigravity.installer {
        Some(installer) => installer.status().borrow().clone(),
        None => Status::NotStarted,
    };
    if let Status::Installing(step) = &install {
        return Ok((format!("installing: {step}"), true));
    }
    let failed = |what: &str| match &install {
        Status::Failed(why) => format!("install failed: {why}. Enter tries again"),
        _ => what.to_string(),
    };
    if let Err(why) = &antigravity.saved_key {
        return Ok((format!("the saved API key could not be read: {why}"), false));
    }
    if key != KeySource::NotSet {
        let text = if key_was_rejected(repo).await? {
            "agy (your login): the API key was rejected".into()
        } else if antigravity.sdk.is_ok() || install == Status::NotStarted {
            "Antigravity SDK (API key)".into()
        } else {
            failed("the SDK is not installed. Enter tries again")
        };
        return Ok((text, false));
    }
    let mut text = match antigravity.agy_status().await {
        AgyStatus::SignedIn => "agy (your login)".to_string(),
        AgyStatus::SignedOut => {
            "not signed in: set the Gemini API key here, or run `agy login`".to_string()
        }
        AgyStatus::TimedOut => "agy did not say in time whether it is signed in".to_string(),
        AgyStatus::Missing => {
            failed("agy is not installed: set the Gemini API key here, or press Enter to install")
        }
    };
    let planner = models.planner.as_deref().unwrap_or_default();
    if provider_of(planner) == Provider::Antigravity {
        text.push_str(". The planner cannot use agy: it needs the API key or a Claude model");
    }
    Ok((text, false))
}

/// Whether the last run fell back to `agy` and the key has not been changed since.
async fn key_was_rejected<D: FoundryDb>(repo: &Repo<D>) -> Result<bool, RunnerError> {
    let records: Vec<AuditRecord> = repo.list().await?;
    let last = records
        .iter()
        .filter(|r| {
            r.action == KEY_CHANGED
                || (r.action == "run.route"
                    && r.details["provider"] == Provider::Antigravity.name())
        })
        .max_by(|a, b| a.at.total_cmp(&b.at));
    Ok(last.is_some_and(|r| {
        r.details["reason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with(KEY_REJECTED))
    }))
}
