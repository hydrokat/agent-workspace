//! One-way import of the legacy Factory store. The legacy files are only read.

use std::path::Path;

use serde::Serialize;
use serde_json::json;

use super::models::*;
use super::repo::{Repo, sha256_hex};
use super::{FoundryDb, FoundryDbError, Table, Write, guard_symlink};
use crate::coordination::store::CoordStore;
use crate::factory::model::{Run, StageState};
use crate::factory::store::FactoryStore;

pub const MIGRATION_MARKER_ID: &str = "migration:legacy_factory";
const MAX_LEGACY_WORKERS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub ideas: usize,
    pub runs: usize,
    pub questions: usize,
    /// The legacy log ended in a half-written line, which was ignored.
    pub truncated: bool,
    pub already_imported: bool,
}

fn legacy(error: crate::factory::FactoryError) -> FoundryDbError {
    FoundryDbError::InvalidInput(format!("legacy Factory store: {error}"))
}

/// The serialized name of a legacy state.
fn label(state: impl Serialize) -> Result<String, FoundryDbError> {
    Ok(serde_json::to_value(state)?
        .as_str()
        .unwrap_or("unknown")
        .to_string())
}

fn run_progress(run: &Run) -> f64 {
    if run.stages.is_empty() {
        return 0.0;
    }
    let done = run
        .stages
        .iter()
        .filter(|s| matches!(s.state, StageState::Succeeded | StageState::Skipped))
        .count();
    done as f64 * 100.0 / run.stages.len() as f64
}

/// Imports ideas as specs, runs as sprints, open questions and, on first use, the
/// worker limit. Returns `None` when there is no legacy store. A log with an
/// unreadable line imports nothing.
pub async fn import_legacy_factory<D: FoundryDb>(
    workspace: &Path,
    repo: &Repo<D>,
) -> Result<Option<MigrationReport>, FoundryDbError> {
    let store = FactoryStore::new(workspace);
    let state_dir = workspace.join(".agent-workspace");
    let coordination = state_dir.join("coordination");
    for path in [
        &state_dir,
        &store.root,
        &store.root.join("events.jsonl"),
        &store.root.join("settings.json"),
        &coordination,
    ] {
        guard_symlink(path)?;
    }
    if !store.exists() {
        return Ok(None);
    }

    let replay = store.replay_all().map_err(legacy)?;
    if replay.log.skipped > 0 {
        return Err(FoundryDbError::InvalidInput(format!(
            "legacy Factory log has {} unreadable line(s); nothing was imported",
            replay.log.skipped
        )));
    }
    let max_workers = if store.root.join("settings.json").exists() {
        let settings = store.settings().map_err(legacy)?;
        Some(settings.max_parallel_agents.clamp(1, MAX_LEGACY_WORKERS) as u32)
    } else {
        None
    };
    let mut open_questions = CoordStore::new(coordination).queries();
    open_questions.retain(|q| q.status == "open" && q.task.starts_with("idea:"));
    open_questions.sort_by(|a, b| a.id.cmp(&b.id));

    let checksum = {
        let questions: Vec<_> = open_questions
            .iter()
            .map(|q| (&q.id, &q.question, &q.options))
            .collect();
        let source = (&replay.ideas, &replay.runs, max_workers, questions);
        sha256_hex(&serde_json::to_vec(&source)?)
    };
    let mut report = MigrationReport {
        ideas: replay.ideas.len(),
        runs: replay.runs.len(),
        questions: open_questions.len(),
        truncated: replay.log.truncated,
        already_imported: false,
    };
    if let Some(marker) = repo.get::<AuditRecord>(MIGRATION_MARKER_ID).await?
        && marker.details["checksum"] == checksum.as_str()
    {
        report.already_imported = true;
        return Ok(Some(report));
    }

    // Everything is converted before the first write.
    let synced_at = repo.now();
    let mut specs = Vec::new();
    for (id, idea) in &replay.ideas {
        let state = label(idea.state)?;
        specs.push(SpecRecord {
            id: id.clone(),
            file_path: format!(".agent-workspace/factory/ideas/{id}.json"),
            content_hash: sha256_hex(&serde_json::to_vec(idea)?),
            progress_pct: if state == "delivered" { 100.0 } else { 0.0 },
            status: state,
            is_hotfix: false,
            staging_url: None,
            synced_at,
        });
    }
    let mut sprints = Vec::new();
    for (id, run) in &replay.runs {
        sprints.push(SprintRecord {
            id: id.clone(),
            file_path: format!(".agent-workspace/factory/runs/{id}/run.json"),
            content_hash: sha256_hex(&serde_json::to_vec(run)?),
            status: label(run.state)?,
            progress_pct: run_progress(run),
            is_hotfix: false,
            staging_url: None,
            synced_at,
        });
    }

    for spec in specs {
        repo.put(spec).await?;
    }
    for sprint in sprints {
        repo.put(sprint).await?;
    }
    for query in open_questions {
        let id = format!("legacy-{}", query.id);
        // An already imported question may have been answered since.
        if repo.get::<QuestionRecord>(&id).await?.is_some() {
            continue;
        }
        repo.put(QuestionRecord {
            severity: None,
            id,
            sprint: None,
            task: None,
            kind: QuestionKind::Decision,
            prompt: query.question,
            options: query.options,
            answer: None,
            kb_checked_paths: Vec::new(),
            kb_vagueness_reason: None,
            status: QuestionStatus::Pending,
            actor: Actor {
                kind: ActorKind::Agent,
                id: query.asked_by,
            },
        })
        .await?;
    }
    if let Some(max_workers) = max_workers
        && repo.get::<FactoryState>(FACTORY_STATE_ID).await?.is_none()
    {
        repo.put(FactoryState {
            max_workers,
            ..FactoryState::default()
        })
        .await?;
    }
    // Written last, so an interrupted import runs again.
    repo.put(AuditRecord {
        id: MIGRATION_MARKER_ID.to_string(),
        at: synced_at,
        actor: Actor {
            kind: ActorKind::System,
            id: "migration".to_string(),
        },
        action: "import_legacy_factory".to_string(),
        subject: ".agent-workspace/factory".to_string(),
        details: json!({
            "checksum": checksum,
            "ideas": report.ideas,
            "runs": report.runs,
            "questions": report.questions,
        }),
    })
    .await?;
    Ok(Some(report))
}

/// The store layout this tandem writes. `schema_version:main` holds the layout a
/// store has; a store without it is version 1 (`v1.33.0` and earlier).
pub const SCHEMA_VERSION: u32 = 2;
pub const SCHEMA_VERSION_ID: &str = "main";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaUpgrade {
    /// An empty store, stamped with the current version.
    Fresh,
    Migrated {
        from: u32,
        tasks: usize,
        slots: usize,
    },
    /// Already at the current version: nothing was written.
    Current,
}

/// A v1 task status in v2 terms, given the state of the task's pull request.
/// A finished task stays `CODING` without an open pull request, so publishing
/// picks it up again. Statuses that are already v2 are kept; anything else is
/// `None`.
pub fn v2_task_status(old: &str, pull_request: Option<&str>) -> Option<&'static str> {
    Some(match old {
        "PENDING" | "QUEUED" => "QUEUED",
        "IN_PROGRESS" | "CODING" => "CODING",
        "BLOCKED" | "BLOCKED_USER" => "BLOCKED_USER",
        "DONE" => match pull_request {
            Some("OPEN") => "PR_OPEN",
            Some("MERGED") => "MERGED",
            _ => "CODING",
        },
        "MERGED" => "MERGED",
        "FAILED" => "FAILED",
        "PR_OPEN" => "PR_OPEN",
        "IN_REVIEW" => "IN_REVIEW",
        "REMEDIATING" => "REMEDIATING",
        "WAITING_CI" => "WAITING_CI",
        "MERGE_READY" => "MERGE_READY",
        _ => return None,
    })
}

/// The state of the most advanced pull request per task: merged, then open.
fn pull_request_states(
    pulls: &[(String, serde_json::Value)],
) -> std::collections::HashMap<String, &'static str> {
    let mut states = std::collections::HashMap::new();
    for (_, pull) in pulls {
        let (Some(task), Some(state)) = (
            pull.get("task").and_then(|v| v.as_str()),
            pull.get("state").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let state = match state {
            "MERGED" => "MERGED",
            "OPEN" => "OPEN",
            _ => continue,
        };
        let entry = states.entry(task.to_string()).or_insert(state);
        if state == "MERGED" {
            *entry = "MERGED";
        }
    }
    states
}

/// Brings the store to `SCHEMA_VERSION` in one batch, so a failure leaves it as
/// it was. Running it again on a current store writes nothing.
pub async fn upgrade_schema<D: FoundryDb>(
    db: &D,
    now: f64,
) -> Result<SchemaUpgrade, FoundryDbError> {
    let stamp = |version: u32| Write::Upsert {
        table: Table::SchemaVersion,
        id: SCHEMA_VERSION_ID.to_string(),
        doc: json!({"version": version, "migrated_at": now}),
    };
    let version = match db.get(Table::SchemaVersion, SCHEMA_VERSION_ID).await? {
        Some(doc) => doc
            .get("version")
            .and_then(|v| v.as_u64())
            .map_or(1, |v| u32::try_from(v).unwrap_or(u32::MAX)),
        None => 1,
    };
    if version >= SCHEMA_VERSION {
        return Ok(SchemaUpgrade::Current);
    }

    let mut empty = true;
    for table in Table::ALL {
        if table != Table::SchemaVersion && !db.list(table).await?.is_empty() {
            empty = false;
            break;
        }
    }
    if empty {
        db.apply(vec![stamp(SCHEMA_VERSION)]).await?;
        return Ok(SchemaUpgrade::Fresh);
    }

    let pulls = pull_request_states(&db.list(Table::PullRequest).await?);
    let mut writes = Vec::new();
    let tasks = db.list(Table::Task).await?;
    for (id, mut doc) in tasks.iter().cloned() {
        let old = doc
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let new = v2_task_status(&old, pulls.get(&id).copied()).ok_or_else(|| {
            FoundryDbError::InvalidInput(format!(
                "task {id} has the unknown status {old:?}; the store was left at version {version}"
            ))
        })?;
        if new != old {
            doc["status"] = json!(new);
            writes.push(Write::Upsert {
                table: Table::Task,
                id,
                doc,
            });
        }
    }
    let slots = db.list(Table::AgentSlot).await?;
    for (id, mut doc) in slots.iter().cloned() {
        if doc.get("role").is_some_and(|r| !r.is_null()) {
            continue;
        }
        let tech_role = doc.get("tech_role").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(role) = SlotRole::for_tech_role(tech_role) {
            doc["role"] = serde_json::to_value(role)?;
            writes.push(Write::Upsert {
                table: Table::AgentSlot,
                id,
                doc,
            });
        }
    }
    writes.push(Write::Upsert {
        table: Table::AuditLog,
        id: format!("schema-migrate-{version}-{SCHEMA_VERSION}"),
        doc: serde_json::to_value(AuditRecord {
            id: String::new(),
            at: now,
            actor: Actor {
                kind: ActorKind::System,
                id: "schema".to_string(),
            },
            action: "schema.migrate".to_string(),
            subject: "schema_version:main".to_string(),
            details: json!({"from": version, "to": SCHEMA_VERSION, "tasks": tasks.len(), "slots": slots.len()}),
        })?,
    });
    writes.push(stamp(SCHEMA_VERSION));
    db.apply(writes).await?;
    Ok(SchemaUpgrade::Migrated {
        from: version,
        tasks: tasks.len(),
        slots: slots.len(),
    })
}
