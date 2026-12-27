//! `tandem spec` CLI subcommands over the workspace store (`StoreDocuments`).

use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::foundry::store::MAX_DOCUMENT_BYTES;
use crate::foundry::store::backup::require_human_caller;
use crate::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use crate::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use crate::foundry::store::repo::Repo;
use crate::planning::markdown::heading_lines;
use crate::planning::specs::{
    delete_phase, delete_task, lint_phase, list_phases, new_phase, new_task, next_phase_number,
    normalize_task, parse_phase, resolve_phase_dir, set_task_status,
};
use crate::planning::waves::{DEFAULT_PARALLEL, plan_waves, waves_section};
use crate::planning::{DocOp, Documents, PlanningError, StoreDocuments, group_by_dir};

#[derive(Args, Debug, PartialEq, Eq)]
pub struct SpecArgs {
    #[arg(long, global = true, help = "workspace root directory")]
    pub root: Option<PathBuf>,

    #[command(subcommand)]
    pub action: SpecAction,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum SpecAction {
    List,
    Show {
        phase: String,
        task: Option<String>,
    },
    NextPhase,
    NextTask {
        phase: String,
    },
    Resolve {
        phase: String,
    },
    NewPhase {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        multi: bool,
        #[arg(long)]
        title: String,
        #[arg(long)]
        branch: String,
        #[arg(long, default_value = "trunk")]
        target: String,
        #[arg(long)]
        pattern: Option<String>,
        #[arg(long)]
        pattern_source: Option<String>,
        /// Leaves out the first task that cleans and rebuilds, and records why
        #[arg(long, value_name = "REASON")]
        no_fresh_start: Option<String>,
    },
    NewTask {
        phase: String,
        #[arg(long)]
        title: String,
        #[arg(long = "type", default_value = "New Feature")]
        task_type: String,
        #[arg(long)]
        depends: Vec<String>,
        #[arg(long = "paths")]
        paths: Vec<String>,
    },
    Lint {
        phase: String,
    },
    SetStatus {
        phase: String,
        task: String,
        status: String,
    },
    Normalize {
        phase: String,
        task: String,
    },
    Waves {
        phase: String,
        #[arg(long, default_value_t = DEFAULT_PARALLEL)]
        max_parallel: usize,
        #[arg(long)]
        write: bool,
    },
    Read {
        id: String,
    },
    Write {
        id: String,
        #[arg(long)]
        base_revision: Option<u64>,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    Edit {
        id: String,
    },
    History {
        id: String,
    },
    Delete {
        phase: String,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        confirm: bool,
    },
    InProgress {
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        clear: bool,
    },
}

pub fn replace_section(body: &str, heading: &str, new_content: &str) -> String {
    let target = heading.trim().to_ascii_lowercase();
    let lines: Vec<&str> = body.split('\n').collect();
    let headings = heading_lines(&lines);
    for (pos, (idx, name)) in headings.iter().enumerate() {
        if *name == target || name.starts_with(&target) {
            let end = headings.get(pos + 1).map_or(lines.len(), |(next, _)| *next);
            let mut out = Vec::new();
            out.extend_from_slice(&lines[..=*idx]);
            let trimmed = new_content.trim_end_matches('\n');
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
            if end < lines.len() {
                out.push("");
                out.extend_from_slice(&lines[end..]);
            }
            return out.join("\n");
        }
    }
    format!(
        "{}\n\n## {}\n{}\n",
        body.trim_end_matches('\n'),
        heading.trim(),
        new_content.trim_end_matches('\n')
    )
}

pub fn read_bounded_stdin() -> Result<String, PlanningError> {
    let mut buf = Vec::new();
    std::io::stdin()
        .take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_DOCUMENT_BYTES {
        return Err(PlanningError::Invalid(format!(
            "stdin exceeds {MAX_DOCUMENT_BYTES} bytes"
        )));
    }
    String::from_utf8(buf).map_err(|e| PlanningError::Invalid(format!("invalid UTF-8: {e}")))
}

pub fn classify_spec_kind(id: &str) -> DocumentKind {
    if id.ends_with("/impl.md") {
        DocumentKind::SpecImpl
    } else if id.starts_with("specs/compiled/") {
        DocumentKind::SpecIndex
    } else {
        DocumentKind::SpecTask
    }
}

pub fn current_actor() -> Actor {
    if let Ok(role) = std::env::var("TANDEM_ROLE")
        && !role.trim().is_empty()
    {
        return Actor {
            kind: ActorKind::Agent,
            id: role,
        };
    }
    let id = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_string());
    Actor {
        kind: ActorKind::User,
        id,
    }
}

pub async fn exec_spec_action<D: crate::foundry::store::FoundryDb>(
    action: &SpecAction,
    repo: &Repo<D>,
    actor: Actor,
) -> Result<(Value, i32), PlanningError> {
    let store = DocumentStore::new(repo.clone());
    let docs = StoreDocuments::new(store.clone(), actor.clone());

    match action {
        SpecAction::List => {
            let phases = list_phases(&docs).await?;
            Ok((json!({ "phases": phases }), 0))
        }
        SpecAction::Show { phase, task } => {
            let dir = resolve_phase_dir(&docs, phase).await?;
            let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
            let files = group_by_dir(entries, "specs")
                .remove(&dir)
                .unwrap_or_default();
            let parsed = parse_phase(&dir, &files);
            if let Some(tid) = task {
                let found = parsed
                    .tasks
                    .iter()
                    .find(|t| t.id == *tid)
                    .ok_or_else(|| PlanningError::NotFound(format!("task not found: {tid}")))?;
                return Ok((
                    json!({ "phase": parsed.dir, "title": parsed.title, "task": found }),
                    0,
                ));
            }
            Ok((serde_json::to_value(parsed)?, 0))
        }
        SpecAction::NextPhase => {
            let next = next_phase_number(&docs).await?;
            Ok((json!({ "next": format!("{next:03}") }), 0))
        }
        SpecAction::NextTask { phase } => {
            let dir = resolve_phase_dir(&docs, phase).await?;
            let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
            let files = group_by_dir(entries, "specs")
                .remove(&dir)
                .unwrap_or_default();
            let parsed = parse_phase(&dir, &files);
            let max_n = parsed
                .tasks
                .iter()
                .filter_map(|t| t.id.split('-').nth(1)?.parse::<u32>().ok())
                .max()
                .unwrap_or(0);
            Ok((json!({ "next": format!("t-{:03}", max_n + 1) }), 0))
        }
        SpecAction::Resolve { phase } => {
            let dir = resolve_phase_dir(&docs, phase).await?;
            Ok((json!({ "phase": dir, "path": format!("specs/{dir}") }), 0))
        }
        SpecAction::NewPhase {
            repo: repo_slug,
            multi,
            title,
            branch,
            target,
            pattern,
            pattern_source,
            no_fresh_start,
        } => {
            if repo_slug.is_some() == *multi {
                return Err(PlanningError::Invalid(
                    "choose exactly one of --repo <slug> or --multi".to_string(),
                ));
            }
            let slug = repo_slug.as_deref().unwrap_or("multi");
            let (dir, files) = new_phase(
                &docs,
                slug,
                *multi,
                title,
                branch,
                target,
                pattern.as_deref(),
                pattern_source.as_deref(),
                no_fresh_start.as_deref(),
            )
            .await?;
            Ok((
                json!({ "phase": dir, "path": format!("specs/{dir}"), "files": files }),
                0,
            ))
        }
        SpecAction::NewTask {
            phase,
            title,
            task_type,
            depends,
            paths,
        } => {
            let (dir, task_id, delivery) =
                new_task(&docs, phase, title, task_type, depends, paths).await?;
            Ok((
                json!({
                    "task": task_id,
                    "file": format!("specs/{dir}/{task_id}.md"),
                    "delivery": delivery,
                    "warnings": [],
                }),
                0,
            ))
        }
        SpecAction::Lint { phase } => {
            let dir = resolve_phase_dir(&docs, phase).await?;
            let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
            let files = group_by_dir(entries, "specs")
                .remove(&dir)
                .unwrap_or_default();
            let report = lint_phase(&dir, &files)?;
            let code = if report.ok { 0 } else { 1 };
            Ok((serde_json::to_value(report)?, code))
        }
        SpecAction::SetStatus {
            phase,
            task,
            status,
        } => {
            let (from, to, files) = set_task_status(&docs, phase, task, status).await?;
            Ok((
                json!({ "task": task, "from": from, "to": to, "changed": !files.is_empty(), "files": files }),
                0,
            ))
        }
        SpecAction::Normalize { phase, task } => {
            let (dir, added) = normalize_task(&docs, phase, task).await?;
            Ok((
                json!({ "task": task, "added": added, "file": format!("specs/{dir}/{task}.md") }),
                0,
            ))
        }
        SpecAction::Waves {
            phase,
            max_parallel,
            write,
        } => {
            let dir = resolve_phase_dir(&docs, phase).await?;
            let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
            let files = group_by_dir(entries, "specs")
                .remove(&dir)
                .unwrap_or_default();
            let parsed = parse_phase(&dir, &files);
            let plan = plan_waves(
                &parsed,
                *max_parallel,
                &[],
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
            )?;
            if *write && let Some(impl_text) = files.get("impl.md") {
                let sec = waves_section(&plan);
                let new_impl = replace_section(
                    impl_text,
                    "Parallel Waves",
                    sec.strip_prefix("## Parallel Waves\n").unwrap_or(&sec),
                );
                docs.apply(vec![DocOp::Put {
                    id: format!("specs/{dir}/impl.md"),
                    kind: DocumentKind::SpecImpl,
                    media_type: DocumentMediaType::Markdown,
                    body: new_impl,
                }])
                .await?;
            }
            let mut val = serde_json::to_value(&plan)?;
            val["phase"] = json!(dir);
            Ok((val, 0))
        }
        SpecAction::Read { id } => {
            let doc = store
                .get(id)
                .await?
                .ok_or_else(|| PlanningError::NotFound(format!("document not found: {id}")))?;
            Ok((
                json!({
                    "id": doc.id,
                    "revision": doc.revision,
                    "content_hash": doc.content_hash,
                    "body": doc.body,
                    "updated_by": doc.updated_by,
                    "updated_at": doc.updated_at,
                }),
                0,
            ))
        }
        SpecAction::Write {
            id,
            base_revision,
            section,
            file,
        } => {
            let input = match file {
                Some(path) => {
                    let meta = std::fs::symlink_metadata(path)?;
                    if meta.file_type().is_symlink() || meta.len() > MAX_DOCUMENT_BYTES as u64 {
                        return Err(PlanningError::Invalid(
                            "unsafe or oversized input file".to_string(),
                        ));
                    }
                    std::fs::read_to_string(path)?
                }
                None => read_bounded_stdin()?,
            };
            let body = if let Some(sec) = section {
                let existing = store
                    .get(id)
                    .await?
                    .ok_or_else(|| PlanningError::NotFound(format!("document not found: {id}")))?;
                replace_section(&existing.body, sec, &input)
            } else {
                input
            };
            let expected = match base_revision {
                Some(0) => ExpectedRevision::New,
                Some(rev) => ExpectedRevision::Exact(*rev),
                None => ExpectedRevision::Any,
            };
            let outcome = store
                .put(
                    DocWriteOp {
                        id: id.clone(),
                        kind: classify_spec_kind(id),
                        media_type: DocumentMediaType::Markdown,
                        body,
                        meta: json!({}),
                        expected,
                    },
                    actor,
                )
                .await?;
            Ok((
                json!({
                    "id": outcome.record.id,
                    "revision": outcome.record.revision,
                    "content_hash": outcome.record.content_hash,
                    "secret_findings": outcome.secret_findings,
                }),
                0,
            ))
        }
        SpecAction::Edit { id } => {
            require_human_caller("spec edit").map_err(|e| PlanningError::Refused(e.to_string()))?;
            let existing = store
                .get(id)
                .await?
                .ok_or_else(|| PlanningError::NotFound(format!("document not found: {id}")))?;
            let editor = std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .unwrap_or_else(|_| "vi".to_string());
            let tmp = std::env::temp_dir().join(format!("tandem-edit-{}.md", uuid::Uuid::new_v4()));
            std::fs::write(&tmp, &existing.body)?;
            let status = std::process::Command::new(editor).arg(&tmp).status()?;
            if !status.success() {
                let _ = std::fs::remove_file(&tmp);
                return Err(PlanningError::Refused("editor exited non-zero".to_string()));
            }
            let updated = std::fs::read_to_string(&tmp)?;
            let _ = std::fs::remove_file(&tmp);
            let outcome = store
                .put(
                    DocWriteOp {
                        id: id.clone(),
                        kind: existing.kind,
                        media_type: existing.media_type,
                        body: updated,
                        meta: existing.meta,
                        expected: ExpectedRevision::Exact(existing.revision),
                    },
                    actor,
                )
                .await?;
            Ok((
                json!({ "id": outcome.record.id, "revision": outcome.record.revision }),
                0,
            ))
        }
        SpecAction::History { id } => {
            let revs = store.history(id).await?;
            Ok((json!({ "id": id, "revisions": revs }), 0))
        }
        SpecAction::Delete {
            phase,
            task,
            confirm,
        } => {
            if !confirm {
                return Err(PlanningError::Refused(
                    "spec delete requires --confirm".to_string(),
                ));
            }
            let (dir, deleted) = match task {
                Some(task_id) => delete_task(&docs, phase, task_id).await?,
                None => delete_phase(&docs, phase).await?,
            };
            repo.audit(
                actor,
                "spec.delete",
                &dir,
                json!({ "task": task, "deleted": deleted }),
            )
            .await
            .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((
                json!({ "phase": dir, "task": task, "deleted": deleted }),
                0,
            ))
        }
        SpecAction::InProgress { note, clear } => {
            let doc_id = "specs/in-progress.md";
            if *clear {
                let _ = store.delete(doc_id, ExpectedRevision::Any, actor).await;
                return Ok((json!({ "cleared": true }), 0));
            }
            if let Some(text) = note {
                let existing = store.get(doc_id).await?;
                let next_body = match existing {
                    Some(doc) => format!("{}\n- {}\n", doc.body.trim_end(), text.trim()),
                    None => format!("# In Progress\n\n## Active Tasks\n- {}\n", text.trim()),
                };
                let outcome = store
                    .put(
                        DocWriteOp {
                            id: doc_id.to_string(),
                            kind: DocumentKind::SpecIndex,
                            media_type: DocumentMediaType::Markdown,
                            body: next_body,
                            meta: json!({}),
                            expected: ExpectedRevision::Any,
                        },
                        actor,
                    )
                    .await?;
                return Ok((
                    json!({ "revision": outcome.record.revision, "note": text }),
                    0,
                ));
            }
            let body = store.get(doc_id).await?.map(|d| d.body).unwrap_or_default();
            Ok((json!({ "id": doc_id, "body": body }), 0))
        }
    }
}

#[cfg(unix)]
pub fn run_spec_cmd(args: &SpecArgs) -> Result<(), anyhow::Error> {
    use crate::foundry::store::client::RemoteDb;
    use crate::foundry::store::service::ensure_service_running_with;

    if matches!(args.action, SpecAction::Edit { .. }) {
        require_human_caller("spec edit")?;
    }
    let workspace = crate::store_cmd::resolve_root(args.root.as_deref())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (output, code) = runtime.block_on(async {
        let client = ensure_service_running_with(
            &workspace,
            env!("CARGO_PKG_VERSION"),
            crate::store_cmd::spawn_service,
        )
        .await
        .map_err(|e| PlanningError::Invalid(e.to_string()))?;
        let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
        exec_spec_action(&args.action, &repo, current_actor()).await
    })?;
    println!("{}", serde_json::to_string(&output)?);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run_spec_cmd(_args: &SpecArgs) -> Result<(), anyhow::Error> {
    anyhow::bail!("tandem spec needs Unix domain sockets; on Windows, run tandem inside WSL")
}
