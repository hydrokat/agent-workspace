//! One-way import of the legacy Factory store. The legacy files are only read.

use std::io::Write as _;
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
pub const MAX_LEGACY_LOG_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LEGACY_SETTINGS_BYTES: u64 = 1024 * 1024;
const MAX_PROPOSAL_TIMEOUT_SECS: u64 = 3600;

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
    for (name, limit) in [
        ("events.jsonl", MAX_LEGACY_LOG_BYTES),
        ("settings.json", MAX_LEGACY_SETTINGS_BYTES),
    ] {
        if std::fs::metadata(store.root.join(name)).is_ok_and(|m| m.len() > limit) {
            return Err(FoundryDbError::InvalidInput(format!(
                "legacy Factory {name} is over {} MiB; nothing was imported",
                limit / (1024 * 1024)
            )));
        }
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
    // A question's id is read from inside its file, unlike idea and run ids.
    if let Some(query) = open_questions.iter().find(|q| !plain_id(&q.id)) {
        return Err(FoundryDbError::InvalidInput(format!(
            "legacy question id {:?} is not a plain name; nothing was imported",
            query.id
        )));
    }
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
            progress_pct: 0,
            resolved_at: None,
            repo_id: None,
            room_id: None,
            priority: None,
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

fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn counted(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

#[derive(Serialize)]
struct Proposal<'a> {
    test: &'a [Vec<String>],
    lint: &'a [Vec<String>],
    timeout_secs: u64,
}

/// Factory Mode's confirmed check commands as an unconfirmed checks file: the
/// first target is active and the others are comments. `None` when there are none.
fn checks_proposal(workspace: &Path) -> Result<Option<String>, FoundryDbError> {
    let settings = FactoryStore::new(workspace).settings().map_err(legacy)?;
    let plain = |text: &str| !text.chars().any(char::is_control);
    let mut text = String::new();
    for (target, checks) in &settings.checks {
        let commands = || checks.test.iter().chain(&checks.lint);
        if checks.confirmed_by.is_none()
            || commands().next().is_none()
            || !plain(target)
            || !commands().flatten().all(|arg| plain(arg))
        {
            continue;
        }
        let block = toml::to_string(&Proposal {
            test: &checks.test,
            lint: &checks.lint,
            timeout_secs: checks.timeout_secs.clamp(1, MAX_PROPOSAL_TIMEOUT_SECS),
        })
        .map_err(|e| FoundryDbError::InvalidInput(format!("checks proposal: {e}")))?;
        if text.is_empty() {
            text = format!(
                "# Proposed from Factory Mode's checks for {target}. Nothing is pushed until you\n\
                 # review them and add confirmed_by = \"<your name>\", or delete this file.\n{block}"
            );
        } else {
            text.push_str(&format!("\n# Factory Mode's checks for {target}:\n"));
            for line in block.lines() {
                text.push_str(&format!("# {line}\n"));
            }
        }
    }
    Ok((!text.is_empty()).then_some(text))
}

fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(text.as_bytes())
}

async fn import_and_mark<D: FoundryDb>(
    workspace: &Path,
    checks_path: &Path,
    repo: &Repo<D>,
) -> Result<Vec<String>, FoundryDbError> {
    let Some(report) = import_legacy_factory(workspace, repo).await? else {
        return Ok(Vec::new());
    };
    let mut state = repo.factory_state().await?;
    state.legacy_imported = true;
    repo.put(state).await?;

    let mut notices = Vec::new();
    if report.ideas + report.runs + report.questions > 0 {
        notices.push(format!(
            "Imported from Factory Mode: {}, {}, {}. Approvals, permission grants and sign-in \
             confirmations were not imported: confirm them again here.",
            counted(report.ideas, "idea"),
            counted(report.runs, "run"),
            counted(report.questions, "open question"),
        ));
    }
    let name = checks_path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    match checks_proposal(workspace) {
        Ok(None) => {}
        Ok(Some(text)) => notices.push(match write_new(checks_path, &text) {
            Ok(()) => format!(
                "Factory Mode's check commands are in {name}, unconfirmed: nothing is pushed \
                 until you set confirmed_by there, or delete the file."
            ),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                format!("{name} already exists, so Factory Mode's check commands were not copied.")
            }
            Err(error) => format!("Factory Mode's check commands were not copied: {error}"),
        }),
        Err(error) => notices.push(format!(
            "Factory Mode's check commands were not copied: {error}"
        )),
    }
    Ok(notices)
}

/// Imports Factory Mode's data on the first start that finds it, and returns
/// what to tell the user. A refused import is tried again on the next start.
pub async fn import_once<D: FoundryDb>(
    workspace: &Path,
    checks_path: &Path,
    repo: &Repo<D>,
) -> Vec<String> {
    let result = match repo.get::<FactoryState>(FACTORY_STATE_ID).await {
        Ok(Some(state)) if state.legacy_imported => return Vec::new(),
        Ok(_) => import_and_mark(workspace, checks_path, repo).await,
        Err(error) => Err(error),
    };
    result.unwrap_or_else(|error| vec![format!("Factory Mode data was not imported: {error}")])
}

/// The store layout this tandem writes. `schema_version:main` holds the layout a
/// store has; a store without it is version 1 (`v1.33.0` and earlier).
pub const SCHEMA_VERSION: u32 = 3;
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
    let default_meta = || -> Result<Write, FoundryDbError> {
        Ok(Write::Upsert {
            table: Table::WorkspaceMeta,
            id: WORKSPACE_META_ID.to_string(),
            doc: serde_json::to_value(WorkspaceMetaRecord {
                id: String::new(),
                authority: WorkspaceAuthority::Files,
                workspace_id: uuid::Uuid::new_v4().to_string(),
                migrated_at: None,
                migration: None,
            })?,
        })
    };
    let version = match db.get(Table::SchemaVersion, SCHEMA_VERSION_ID).await? {
        Some(doc) => doc
            .get("version")
            .and_then(|v| v.as_u64())
            .map_or(1, |v| u32::try_from(v).unwrap_or(u32::MAX)),
        None => 1,
    };
    if version > SCHEMA_VERSION {
        return Err(FoundryDbError::InvalidInput(format!(
            "database schema version {version} is newer than this tandem supports \
             (requires schema version {SCHEMA_VERSION} or older); upgrade tandem"
        )));
    }
    if version == SCHEMA_VERSION {
        return Ok(SchemaUpgrade::Current);
    }

    let mut empty = true;
    for table in Table::ALL {
        if !matches!(table, Table::SchemaVersion | Table::WorkspaceMeta)
            && !db.list(table).await?.is_empty()
        {
            empty = false;
            break;
        }
    }
    if empty {
        let mut writes = Vec::new();
        if db
            .get(Table::WorkspaceMeta, WORKSPACE_META_ID)
            .await?
            .is_none()
        {
            writes.push(default_meta()?);
        }
        writes.push(stamp(SCHEMA_VERSION));
        db.apply(writes).await?;
        return Ok(SchemaUpgrade::Fresh);
    }

    let mut writes = Vec::new();
    let (migrated_tasks, migrated_slots) = if version < 2 {
        let pulls = pull_request_states(&db.list(Table::PullRequest).await?);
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
        (tasks.len(), slots.len())
    } else {
        (0, 0)
    };
    if db
        .get(Table::WorkspaceMeta, WORKSPACE_META_ID)
        .await?
        .is_none()
    {
        writes.push(default_meta()?);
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
            details: json!({"from": version, "to": SCHEMA_VERSION, "tasks": migrated_tasks, "slots": migrated_slots}),
        })?,
    });
    writes.push(stamp(SCHEMA_VERSION));
    db.apply(writes).await?;
    Ok(SchemaUpgrade::Migrated {
        from: version,
        tasks: migrated_tasks,
        slots: migrated_slots,
    })
}
