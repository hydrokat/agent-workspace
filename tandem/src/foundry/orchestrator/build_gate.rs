//! `/build` on a reviewed plan: the plan must be the version the user reviewed,
//! and it must be in a sprint. When no sprint holds it, `/build` asks before it
//! creates one or adds the plan to the open sprint, and undoes that change if
//! the build cannot start.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::contract;
use super::plan_review::plan_files;
use super::state_machine::{OrchestratorError, TransitionCommand};
use super::{Orchestrator, TransitionRequest};
use crate::factory::broker::checks::SprintChange;
use crate::foundry::store::models::{
    Actor, ActorKind, AuditRecord, FactoryStatus, QuestionKind, QuestionRecord, QuestionStatus,
    SprintRecord, TaskRecord, TaskStatus,
};
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// Changes `sprints/` the way the `pm-*` skills do; `sprints.py` unless a test
/// says otherwise.
pub type SprintTool = Arc<dyn Fn(&Path, &SprintChange) -> Result<Value, String> + Send + Sync>;

const QUESTION_PREFIX: &str = "question-build-";
const NO: &str = "No";

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("only you can do this, not an agent")]
    UserOnly,
    #[error("{spec} changed after review: {}. Review it again with /plan, or /revise <note>.", files.join(", "))]
    Drift { spec: String, files: Vec<String> },
    #[error("{spec} is in no open sprint, and {sprint} is locked. Unlock or close {sprint} first.")]
    Locked { spec: String, sprint: String },
    #[error("{0}")]
    NotReady(String),
    #[error("the sprint could not be changed: {0}")]
    Sprint(String),
    #[error(transparent)]
    Orchestrator(#[from] OrchestratorError),
    #[error(transparent)]
    Store(#[from] FoundryDbError),
}

#[derive(Debug, Clone, PartialEq)]
pub enum BuildStep {
    /// The Foundry is executing `sprint`.
    Built { sprint: String, changed: bool },
    /// A yes/no question waits before a sprint is created or changed.
    Offered { question: String, prompt: String },
    /// The user said no; nothing changed.
    Declined { spec: String },
}

pub struct BuildGate<D: FoundryDb> {
    repo: Repo<D>,
    orchestrator: Arc<Orchestrator<D>>,
    sync: Arc<MarkdownSync<D>>,
    workspace: PathBuf,
    tool: SprintTool,
}

impl<D: FoundryDb> BuildGate<D> {
    pub fn new(
        repo: Repo<D>,
        orchestrator: Arc<Orchestrator<D>>,
        sync: Arc<MarkdownSync<D>>,
        workspace: PathBuf,
    ) -> Self {
        Self {
            repo,
            orchestrator,
            sync,
            workspace,
            tool: Arc::new(crate::factory::broker::checks::sprint_via_sprints_py),
        }
    }

    pub fn with_sprint_tool(mut self, tool: SprintTool) -> Self {
        self.tool = tool;
        self
    }

    /// Builds the plan under review, in `sprint` when given.
    pub async fn build(
        &self,
        sprint: Option<&str>,
        actor: &Actor,
    ) -> Result<BuildStep, BuildError> {
        self.require_user(actor, "build").await?;
        let spec = self.reviewed_spec().await?;
        let sprints: Vec<SprintRecord> = self.repo.list().await?;
        let sprint = match sprint {
            Some(id) => match sprints.iter().find(|s| s.id == id) {
                Some(found) if found.status != "closed" => Some(found.id.clone()),
                Some(_) => return Err(BuildError::NotReady(format!("{id} is closed."))),
                None => return Err(BuildError::NotReady(format!("There is no sprint {id}."))),
            },
            None => self.holder(&spec, &sprints).await?,
        };
        if let Some(sprint) = sprint {
            self.start(&sprint, actor).await?;
            return Ok(BuildStep::Built {
                sprint,
                changed: false,
            });
        }
        let change = self.change_for(&spec, &sprints).await?;
        self.offer(&spec, &change, &sprints).await
    }

    /// Settles the answer to a `/build` question. `None` when `question` is not one.
    pub async fn settle(
        &self,
        question: &str,
        answer: &str,
        actor: &Actor,
    ) -> Result<Option<BuildStep>, BuildError> {
        let Some(spec) = question.strip_prefix(QUESTION_PREFIX) else {
            return Ok(None);
        };
        let record: QuestionRecord = self
            .repo
            .get(question)
            .await?
            .ok_or_else(|| BuildError::NotReady(format!("There is no question {question}.")))?;
        // An agent's suggested answer leaves the question in progress; the user still decides.
        if !matches!(
            record.status,
            QuestionStatus::Pending | QuestionStatus::Processing
        ) {
            return Err(BuildError::NotReady(
                "That question is already answered.".into(),
            ));
        }
        self.require_user(actor, "build").await?;
        let answer = contract::choose(&record.options, answer)?.to_string();
        self.repo
            .answer_question(question, &answer, actor.clone())
            .await?;
        if answer == NO {
            return Ok(Some(BuildStep::Declined {
                spec: spec.to_string(),
            }));
        }
        if self.reviewed_spec().await? != spec {
            return Err(BuildError::NotReady(format!(
                "{spec} is no longer the plan under review."
            )));
        }
        let sprints: Vec<SprintRecord> = self.repo.list().await?;
        if let Some(sprint) = self.holder(spec, &sprints).await? {
            self.start(&sprint, actor).await?;
            return Ok(Some(BuildStep::Built {
                sprint,
                changed: false,
            }));
        }
        let change = self.change_for(spec, &sprints).await?;
        let sprint = self.apply_change(spec, &change, &sprints, actor).await?;
        Ok(Some(BuildStep::Built {
            sprint,
            changed: true,
        }))
    }

    async fn require_user(&self, actor: &Actor, command: &str) -> Result<(), BuildError> {
        if actor.kind == ActorKind::User {
            return Ok(());
        }
        self.repo
            .audit(
                actor.clone(),
                "orchestrator.refused",
                "build",
                json!({ "command": command, "reason": "user-only" }),
            )
            .await?;
        Err(BuildError::UserOnly)
    }

    /// The plan under review, unchanged since it was reviewed.
    async fn reviewed_spec(&self) -> Result<String, BuildError> {
        let state = self.repo.factory_state().await?;
        let (FactoryStatus::PlanReview, Some(spec)) = (state.status, state.current_spec) else {
            return Err(BuildError::NotReady(
                "No plan is waiting for review: /plan reviews one first.".into(),
            ));
        };
        let changed = self.drift(&spec).await?;
        if !changed.is_empty() {
            return Err(BuildError::Drift {
                spec,
                files: changed,
            });
        }
        Ok(spec)
    }

    /// Every plan file added, removed or changed since the latest review.
    pub async fn drift(&self, spec: &str) -> Result<Vec<String>, BuildError> {
        let audits: Vec<AuditRecord> = self.repo.list().await?;
        let reviewed = audits
            .iter()
            .filter(|a| a.action == "plan.ready" && a.subject == spec)
            .max_by_key(|a| a.details["review"].as_u64().unwrap_or(0))
            .ok_or_else(|| {
                BuildError::NotReady(format!("{spec} has not been reviewed: /plan reviews it."))
            })?;
        let before: BTreeMap<String, String> = reviewed.details["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                Some((
                    f["name"].as_str()?.to_string(),
                    f["sha256"].as_str()?.to_string(),
                ))
            })
            .collect();
        let now = if self
            .sync
            .is_store_authority()
            .await
            .map_err(|e| BuildError::NotReady(e.to_string()))?
        {
            self.sync
                .stored_plan_hashes(spec)
                .await
                .map_err(|e| BuildError::NotReady(e.to_string()))?
        } else {
            plan_files(&self.workspace, spec)
        };
        let names: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
        Ok(names
            .into_iter()
            .filter(|name| before.get(*name) != now.get(*name))
            .cloned()
            .collect())
    }

    /// The sprint, not closed, that the plan's tasks belong to.
    async fn holder(
        &self,
        spec: &str,
        sprints: &[SprintRecord],
    ) -> Result<Option<String>, BuildError> {
        let tasks: Vec<TaskRecord> = self.repo.list().await?;
        let held: BTreeSet<&str> = tasks
            .iter()
            .filter(|t| t.spec.as_deref() == Some(spec))
            .filter_map(|t| t.sprint.as_deref())
            .collect();
        Ok(sprints
            .iter()
            .find(|s| s.status != "closed" && held.contains(s.id.as_str()))
            .map(|s| s.id.clone()))
    }

    /// What `/build` would change for a plan no sprint holds.
    async fn change_for(
        &self,
        spec: &str,
        sprints: &[SprintRecord],
    ) -> Result<SprintChange, BuildError> {
        let effort = self.effort(spec).await?;
        let phase = spec.to_string();
        if let Some(locked) = sprints.iter().find(|s| s.status == "locked") {
            return Err(BuildError::Locked {
                spec: phase,
                sprint: locked.id.clone(),
            });
        }
        Ok(match sprints.iter().find(|s| s.status == "open") {
            Some(open) => SprintChange::AddPhase {
                sprint: open.id.clone(),
                phase,
                effort,
            },
            None => SprintChange::Create { phase, effort },
        })
    }

    /// Half a day per task not merged, at least half a day, as `sprints.py` counts.
    async fn effort(&self, spec: &str) -> Result<f64, BuildError> {
        let tasks: Vec<TaskRecord> = self.repo.list().await?;
        let open = tasks
            .iter()
            .filter(|t| t.spec.as_deref() == Some(spec) && t.status != TaskStatus::Merged)
            .count();
        Ok((open as f64 * 0.5).max(0.5))
    }

    async fn offer(
        &self,
        spec: &str,
        change: &SprintChange,
        sprints: &[SprintRecord],
    ) -> Result<BuildStep, BuildError> {
        let (prompt, yes) = match change {
            SprintChange::Create { effort, .. } => (
                format!(
                    "{spec} is in no open sprint. Create a sprint for it ({effort:.1} days of work)?"
                ),
                format!("Yes, create a sprint for {spec}"),
            ),
            SprintChange::AddPhase { sprint, effort, .. } => {
                let load = sprints
                    .iter()
                    .find(|s| &s.id == sprint)
                    .and_then(|s| self.capacity(&s.file_path))
                    .map(|(committed, limit)| {
                        let after = committed + effort;
                        let over = if after > limit { " That is over capacity." } else { "" };
                        format!(" It takes {sprint} from {committed:.1} to {after:.1} of {limit:.1} days.{over}")
                    })
                    .unwrap_or_default();
                (
                    format!(
                        "{spec} is in no open sprint. Add it to {sprint} ({effort:.1} days of work)?{load}"
                    ),
                    format!("Yes, add {spec} to {sprint}"),
                )
            }
        };
        let question = format!("{QUESTION_PREFIX}{spec}");
        self.repo
            .put(QuestionRecord {
                id: question.clone(),
                sprint: None,
                task: None,
                kind: QuestionKind::Decision,
                prompt: prompt.clone(),
                options: vec![yes, NO.to_string()],
                answer: None,
                kb_checked_paths: Vec::new(),
                kb_vagueness_reason: None,
                status: QuestionStatus::Pending,
                actor: system(),
                severity: None,
                progress_pct: 0,
                resolved_at: None,
                repo_id: None,
                room_id: None,
                priority: None,
            })
            .await?;
        self.repo
            .audit(
                system(),
                "build.offered",
                spec,
                json!({ "change": describe(change) }),
            )
            .await?;
        Ok(BuildStep::Offered { question, prompt })
    }

    /// The committed and limit days in a sprint file's metadata.
    fn capacity(&self, file_path: &str) -> Option<(f64, f64)> {
        let path = self.workspace.join(file_path);
        if !std::fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() <= 256 * 1024)
        {
            return None;
        }
        let text = std::fs::read_to_string(path).ok()?;
        let days = |field: &str| {
            text.lines().find_map(|line| {
                let rest = line.trim().strip_prefix(&format!("- **{field}**:"))?;
                rest.split_whitespace().next()?.parse::<f64>().ok()
            })
        };
        Some((
            days("Committed Capacity")?,
            days("AI-Assisted Capacity Limit")?,
        ))
    }

    /// Runs the change, imports it and starts the build; undoes the change when
    /// any step fails.
    async fn apply_change(
        &self,
        spec: &str,
        change: &SprintChange,
        sprints: &[SprintRecord],
        actor: &Actor,
    ) -> Result<String, BuildError> {
        let tasks: Vec<TaskRecord> = self.repo.list().await?;
        let before: Vec<(String, Option<String>)> = tasks
            .into_iter()
            .filter(|t| t.spec.as_deref() == Some(spec))
            .map(|t| (t.id, t.sprint))
            .collect();
        let saved = match change {
            SprintChange::AddPhase { sprint, .. } => {
                let file = sprints
                    .iter()
                    .find(|s| &s.id == sprint)
                    .map(|s| self.workspace.join(&s.file_path))
                    .ok_or_else(|| BuildError::NotReady(format!("There is no sprint {sprint}.")))?;
                let bytes = std::fs::read(&file).map_err(|e| BuildError::Sprint(e.to_string()))?;
                Some((file, bytes))
            }
            SprintChange::Create { .. } => None,
        };
        let existing = self.sprint_dirs();
        let workspace = self.workspace.clone();
        let tool = self.tool.clone();
        let owned = change.clone();
        let ran = tokio::task::spawn_blocking(move || tool(&workspace, &owned))
            .await
            .map_err(|e| BuildError::Sprint(e.to_string()))
            .and_then(|out| out.map_err(BuildError::Sprint));
        let sprint = match (change, &ran) {
            (SprintChange::AddPhase { sprint, .. }, _) => sprint.clone(),
            (SprintChange::Create { .. }, Ok(output)) => {
                output["sprint"].as_str().unwrap_or_default().to_string()
            }
            (SprintChange::Create { .. }, Err(_)) => String::new(),
        };
        let started = match ran {
            Ok(_) => self.import_and_start(spec, &sprint, actor).await,
            Err(error) => Err(error),
        };
        if let Err(error) = started {
            let created: Vec<String> = self.sprint_dirs().difference(&existing).cloned().collect();
            self.undo(&created, saved, &before).await;
            return Err(error);
        }
        self.repo
            .audit(
                actor.clone(),
                "build.sprint_changed",
                spec,
                json!({ "change": describe(change), "sprint": sprint }),
            )
            .await?;
        Ok(sprint)
    }

    async fn import_and_start(
        &self,
        spec: &str,
        sprint: &str,
        actor: &Actor,
    ) -> Result<(), BuildError> {
        if !is_sprint_id(sprint) {
            return Err(BuildError::Sprint(
                "sprints.py did not name the sprint".into(),
            ));
        }
        self.sync
            .sync_all()
            .await
            .map_err(|e| BuildError::Sprint(e.to_string()))?;
        let sprints: Vec<SprintRecord> = self.repo.list().await?;
        if self.holder(spec, &sprints).await?.as_deref() != Some(sprint) {
            return Err(BuildError::Sprint(format!(
                "{sprint} does not hold {spec} after the import"
            )));
        }
        self.start(sprint, actor).await
    }

    async fn start(&self, sprint: &str, actor: &Actor) -> Result<(), BuildError> {
        self.orchestrator
            .apply(TransitionRequest {
                command: TransitionCommand::ReadyForImplementation {
                    sprint: sprint.to_string(),
                },
                actor: actor.clone(),
                correlation_id: None,
            })
            .await?;
        Ok(())
    }

    /// Puts `sprints/` and the plan's tasks back as they were before the change.
    /// The sprint folders in `sprints/`, links left out.
    fn sprint_dirs(&self) -> BTreeSet<String> {
        std::fs::read_dir(self.workspace.join("sprints"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|name| is_sprint_id(name))
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn undo(
        &self,
        created: &[String],
        saved: Option<(PathBuf, Vec<u8>)>,
        before: &[(String, Option<String>)],
    ) {
        for id in created {
            let dir = self.workspace.join("sprints").join(id);
            if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
                let _ = std::fs::remove_dir_all(&dir);
            }
            let _ = self.repo.delete::<SprintRecord>(id).await;
        }
        if let Some((file, bytes)) = saved {
            let _ = std::fs::write(file, bytes);
        }
        let _ = self.sync.sync_all().await;
        for (id, sprint) in before {
            let sprint = sprint.clone();
            let _ = self
                .repo
                .update::<TaskRecord>(id, move |task| task.sprint = sprint)
                .await;
        }
        let _ = self
            .repo
            .audit(
                system(),
                "build.sprint_undone",
                "build",
                json!({ "sprint": created }),
            )
            .await;
    }
}

fn describe(change: &SprintChange) -> Value {
    match change {
        SprintChange::Create { phase, effort } => json!({ "create": phase, "effort": effort }),
        SprintChange::AddPhase {
            sprint,
            phase,
            effort,
        } => {
            json!({ "add": phase, "to": sprint, "effort": effort })
        }
    }
}

fn is_sprint_id(id: &str) -> bool {
    id.strip_prefix("s-").is_some_and(|rest| {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits >= 3
            && rest[digits..].starts_with('-')
            && rest[digits + 1..]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && rest.len() > digits + 1
    })
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "build".into(),
    }
}
