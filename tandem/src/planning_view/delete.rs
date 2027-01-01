//! Deletes an idea or a feasibility report listed in the planning window.

use std::path::Path;

use serde_json::json;

use super::data::{FEASIBILITY_PREFIX, IDEA_PREFIX, PlanningItem, idea_item, report_item, user};
use crate::factory::redact::RedactContext;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::documents::{DocumentStore, ExpectedRevision};
use crate::foundry::store::models::IdeaRecord;
use crate::foundry::store::repo::Repo;
use crate::sources::planning::database_is_in_charge;

const CHANGED: &str = "It changed since it was listed. Press r to reload.";

/// Deletes `listed` only while it is still as it was listed.
pub async fn delete_item<D: FoundryDb>(
    repo: &Repo<D>,
    listed: &PlanningItem,
) -> Result<(), String> {
    if let Some(id) = listed.doc_id.strip_prefix(IDEA_PREFIX) {
        return delete_idea(repo, id, listed).await;
    }
    if listed.doc_id.starts_with(FEASIBILITY_PREFIX) && listed.doc_id.ends_with(".md") {
        return delete_report(repo, listed).await;
    }
    Err(format!("{} cannot be deleted here.", listed.doc_id))
}

async fn delete_idea<D: FoundryDb>(
    repo: &Repo<D>,
    id: &str,
    listed: &PlanningItem,
) -> Result<(), String> {
    let _guard = repo.write_guard().await;
    let idea: IdeaRecord = repo
        .get(id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{id} is no longer there."))?;
    if idea_item(idea.clone(), &RedactContext::from_env()) != *listed {
        return Err(CHANGED.into());
    }
    if idea.spec.is_some() || idea.sprint.is_some() || !idea.task_ids.is_empty() {
        return Err(format!(
            "{id} already has a spec, sprint or tasks, so it is kept."
        ));
    }
    repo.delete::<IdeaRecord>(id)
        .await
        .map_err(|e| e.to_string())?;
    repo.audit(
        user(),
        "foundry.idea.delete",
        id,
        json!({ "via": "window" }),
    )
    .await
    .map_err(|e| e.to_string())
}

async fn delete_report<D: FoundryDb>(repo: &Repo<D>, listed: &PlanningItem) -> Result<(), String> {
    let store = DocumentStore::new(repo.clone());
    let doc_id = listed.doc_id.as_str();
    let doc = store
        .get(doc_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{doc_id} is no longer there."))?;
    if report_item(doc.id, doc.body) != *listed {
        return Err(CHANGED.into());
    }
    store
        .delete(doc_id, ExpectedRevision::Exact(doc.revision), user())
        .await
        .map_err(|e| e.to_string())?;

    let ideas: Vec<IdeaRecord> = repo.list().await.map_err(|e| e.to_string())?;
    let mut unlinked = Vec::new();
    for idea in ideas {
        if idea.feasibility_path.as_deref() != Some(doc_id) {
            continue;
        }
        repo.update::<IdeaRecord>(&idea.id, |idea| {
            idea.feasibility_path = None;
            idea.verdict = None;
        })
        .await
        .map_err(|e| e.to_string())?;
        unlinked.push(idea.id);
    }
    repo.audit(
        user(),
        "feasibility.delete",
        doc_id,
        json!({ "via": "window", "unlinked": unlinked }),
    )
    .await
    .map_err(|e| e.to_string())
}

pub fn delete_in_workspace(workspace: &Path, listed: &PlanningItem) -> Result<(), String> {
    if !database_is_in_charge(workspace) {
        return Err("Deleting needs the workspace store.".to_string());
    }
    #[cfg(unix)]
    return super::data::with_store(
        workspace,
        |repo| async move { delete_item(&repo, listed).await },
    );
    #[cfg(not(unix))]
    Err("Store mode requires Unix domain sockets.".to_string())
}
