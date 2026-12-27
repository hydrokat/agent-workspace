//! `tandem sprint` CLI subcommands over the workspace store (`StoreDocuments`).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::foundry::store::backup::require_human_caller;
use crate::foundry::store::documents::DocumentStore;
use crate::foundry::store::repo::Repo;
use crate::planning::sprints::{
    SprintUpdate, add_phase, backlog, create_sprint, delete_sprint, lint_sprint, list_sprints,
    lock_sprint, next_sprint_number, next_work, resolve_sprint, sprint_status, unlock_sprint,
    update_sprint,
};
use crate::planning::{PlanningError, StoreDocuments};
use crate::spec_cmd::current_actor;

#[derive(Args, Debug, PartialEq, Eq)]
pub struct SprintArgs {
    #[arg(long, global = true, help = "workspace root directory")]
    pub root: Option<PathBuf>,

    #[command(subcommand)]
    pub action: SprintAction,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum SprintAction {
    NextSprint,
    Resolve {
        sprint: Option<String>,
    },
    Create {
        #[arg(long)]
        slug: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        start_date: String,
        #[arg(long)]
        end_date: String,
        #[arg(long, default_value = "10.0")]
        capacity_days: String,
    },
    AddPhase {
        #[arg(long)]
        sprint: Option<String>,
        #[arg(long)]
        phase: String,
        #[arg(long, default_value = "Must Have")]
        moscow: String,
        #[arg(long, default_value = "10.0")]
        reach: String,
        #[arg(long, default_value = "2.0")]
        impact: String,
        #[arg(long, default_value = "0.8")]
        confidence: String,
        #[arg(long, default_value = "1.0")]
        effort: String,
        #[arg(long)]
        hotfix: bool,
        #[arg(long)]
        reason: Option<String>,
    },
    Lock {
        sprint: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    Unlock {
        sprint: Option<String>,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        reason: String,
    },
    List,
    Show {
        sprint: Option<String>,
    },
    Backlog,
    Status {
        sprint: Option<String>,
    },
    NextWork {
        sprint: Option<String>,
    },
    Lint {
        sprint: Option<String>,
    },
    Close {
        sprint: Option<String>,
        #[arg(long)]
        carry_over: bool,
    },
    Cleanup {
        sprint: String,
        #[arg(long)]
        backup: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
    },
    Update {
        sprint: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        start_date: Option<String>,
        #[arg(long)]
        end_date: Option<String>,
        #[arg(long)]
        capacity_days: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        remove_phase: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    Delete {
        sprint: String,
        #[arg(long)]
        confirm: bool,
    },
    Commands,
}

pub async fn exec_sprint_action<D: crate::foundry::store::FoundryDb>(
    action: &SprintAction,
    repo: &Repo<D>,
) -> Result<(Value, i32), PlanningError> {
    let actor = current_actor();
    let docs = StoreDocuments::new(DocumentStore::new(repo.clone()), actor.clone());

    match action {
        SprintAction::NextSprint => {
            let n = next_sprint_number(&docs).await?;
            Ok((json!({ "next": format!("{n:03}") }), 0))
        }
        SprintAction::Resolve { sprint } => {
            let model = resolve_sprint(&docs, sprint.as_deref()).await?;
            Ok((
                json!({
                    "sprint": model.sprint,
                    "number": model.number,
                    "slug": model.slug,
                    "path": format!("sprints/{}", model.sprint),
                    "status": model.status,
                }),
                0,
            ))
        }
        SprintAction::Create {
            slug,
            title,
            start_date,
            end_date,
            capacity_days,
        } => {
            let cap = capacity_days.parse::<f64>().map_err(|_| {
                PlanningError::Invalid(format!("invalid capacity_days {capacity_days:?}"))
            })?;
            let model = create_sprint(&docs, slug, title, start_date, end_date, cap).await?;
            Ok((serde_json::to_value(model)?, 0))
        }
        SprintAction::AddPhase {
            sprint,
            phase,
            moscow,
            reach,
            impact,
            confidence,
            effort,
            hotfix,
            reason,
        } => {
            let parse = |label: &str, v: &str| {
                v.parse::<f64>()
                    .map_err(|_| PlanningError::Invalid(format!("invalid {label} {v:?}")))
            };
            let model = add_phase(
                &docs,
                sprint.as_deref(),
                phase,
                moscow,
                parse("reach", reach)?,
                parse("impact", impact)?,
                parse("confidence", confidence)?,
                parse("effort", effort)?,
                *hotfix,
                reason.as_deref(),
            )
            .await?;
            repo.audit(
                actor,
                "sprint.add_phase",
                &model.sprint,
                json!({ "phase": phase, "moscow": moscow, "hotfix": hotfix }),
            )
            .await
            .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((serde_json::to_value(model)?, 0))
        }
        SprintAction::Lock { sprint, reason } => {
            let model = lock_sprint(&docs, sprint.as_deref(), reason.as_deref()).await?;
            repo.audit(
                actor,
                "sprint.lock",
                &model.sprint,
                json!({ "reason": reason }),
            )
            .await
            .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((json!({ "sprint": model.sprint, "status": model.status }), 0))
        }
        SprintAction::Unlock {
            sprint,
            confirm,
            reason,
        } => {
            require_human_caller("sprint unlock")
                .map_err(|e| PlanningError::Refused(e.to_string()))?;
            let model = unlock_sprint(&docs, sprint.as_deref(), *confirm, reason).await?;
            repo.audit(
                actor,
                "sprint.unlock",
                &model.sprint,
                json!({ "reason": reason }),
            )
            .await
            .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((
                json!({ "sprint": model.sprint, "status": model.status, "reason": reason }),
                0,
            ))
        }
        SprintAction::List => {
            let sprints = list_sprints(&docs).await?;
            Ok((json!({ "sprints": sprints }), 0))
        }
        SprintAction::Show { sprint } => {
            let model = resolve_sprint(&docs, sprint.as_deref()).await?;
            Ok((serde_json::to_value(model)?, 0))
        }
        SprintAction::Backlog => Ok((backlog(&docs).await?, 0)),
        SprintAction::Status { sprint } => Ok((sprint_status(&docs, sprint.as_deref()).await?, 0)),
        SprintAction::NextWork { sprint } => Ok((
            next_work(&docs, sprint.as_deref(), &BTreeSet::new()).await?,
            0,
        )),
        SprintAction::Lint { sprint } => {
            let report = lint_sprint(&docs, sprint.as_deref()).await?;
            let code = if report["ok"] == true { 0 } else { 1 };
            Ok((report, code))
        }
        SprintAction::Close { sprint, carry_over } => {
            let res =
                crate::planning::html::close_sprint(&docs, sprint.as_deref(), *carry_over).await?;
            Ok((res, 0))
        }
        SprintAction::Cleanup {
            sprint,
            backup,
            apply,
        } => {
            require_human_caller("sprint cleanup")
                .map_err(|e| PlanningError::Refused(e.to_string()))?;
            let plan = crate::planning::html::plan_sprint_cleanup(&docs, sprint).await?;
            if !*apply {
                return Ok((json!({ "dry_run": true, "plan": plan }), 0));
            }
            let backup_path = backup.as_deref().ok_or_else(|| {
                PlanningError::Refused(
                    "cleanup --apply requires --backup <verified-backup-path>".to_string(),
                )
            })?;
            let result =
                crate::planning::html::apply_sprint_cleanup(&docs, &plan, backup_path).await?;
            repo.audit(actor, "sprint.cleanup", sprint, result.clone())
                .await
                .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((result, 0))
        }
        SprintAction::Update {
            sprint,
            title,
            start_date,
            end_date,
            capacity_days,
            status,
            remove_phase,
            reason,
        } => {
            let cap = match capacity_days {
                Some(raw) => Some(raw.parse::<f64>().map_err(|_| {
                    PlanningError::Invalid(format!("invalid capacity_days {raw:?}"))
                })?),
                None => None,
            };
            let model = update_sprint(
                &docs,
                sprint.as_deref(),
                SprintUpdate {
                    title: title.clone(),
                    start_date: start_date.clone(),
                    end_date: end_date.clone(),
                    capacity_days: cap,
                    status: status.clone(),
                    remove_phase: remove_phase.clone(),
                    reason: reason.clone(),
                },
            )
            .await?;
            repo.audit(
                actor,
                "sprint.update",
                &model.sprint,
                json!({ "status": model.status, "remove_phase": remove_phase }),
            )
            .await
            .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((serde_json::to_value(model)?, 0))
        }
        SprintAction::Delete { sprint, confirm } => {
            if !confirm {
                return Err(PlanningError::Refused(
                    "sprint delete requires --confirm".to_string(),
                ));
            }
            let (id, deleted) = delete_sprint(&docs, sprint).await?;
            repo.audit(actor, "sprint.delete", &id, json!({ "deleted": deleted }))
                .await
                .map_err(|e| PlanningError::Invalid(e.to_string()))?;
            Ok((json!({ "sprint": id, "deleted": deleted }), 0))
        }
        SprintAction::Commands => Ok((
            json!({
                "commands": [
                    "next-sprint", "resolve", "create", "add-phase", "update", "delete",
                    "lock", "unlock", "list", "show", "backlog", "status", "next-work",
                    "lint", "commands"
                ]
            }),
            0,
        )),
    }
}

#[cfg(unix)]
pub fn run_sprint_cmd(args: &SprintArgs) -> Result<(), anyhow::Error> {
    use crate::foundry::store::client::RemoteDb;
    use crate::foundry::store::service::ensure_service_running_with;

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
        exec_sprint_action(&args.action, &repo).await
    })?;
    println!("{}", serde_json::to_string(&output)?);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run_sprint_cmd(_args: &SprintArgs) -> Result<(), anyhow::Error> {
    anyhow::bail!("tandem sprint needs Unix domain sockets; on Windows, run tandem inside WSL")
}
