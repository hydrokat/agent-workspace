//! From a chosen direction to a plan the user reviews: the planner writes the
//! phase, tandem lints it, checks `tasks.json` against the task files and syncs
//! it, and only then moves the Foundry to plan review.
//!
//! `/revise` sends the plan back to the planner with the user's note (at most
//! [`MAX_REVISIONS`] times), and `/reject` drops it. Both are the user's alone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::intake::label;
use super::plan_diff::{self, TaskView};
use super::planner::{Planner, PlannerError, PlannerMode, PlannerOutcome};
use super::state_machine::{OrchestratorError, TransitionCommand};
use super::{Orchestrator, StateEffect, TransitionRequest};
use crate::foundry::runner::{AgentRunner, RunStatus};
use crate::foundry::store::manifest::{
    MANIFEST_FILE, check_manifest, parse_manifest, read_manifest,
};
use crate::foundry::store::models::{
    Actor, ActorKind, AuditRecord, FactoryStatus, IdeaRecord, IdeaStatus, QuestionKind,
    QuestionRecord, QuestionSeverity, QuestionStatus, TaskRecord,
};
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// How many times one plan may be sent back with `/revise`.
pub const MAX_REVISIONS: usize = 5;
/// How many changes the card lists before it says how many more there are.
pub const CARD_CHANGES: usize = 6;
const MAX_PROBLEMS: usize = 20;
const MAX_OPEN_QUESTIONS: usize = 10;
const MAX_QUESTION_CHARS: usize = 400;
const MAX_PLAN_BYTES: u64 = 256 * 1024;

/// Lints a phase: `Ok` only when the lint ran and passed.
pub type Lint = Arc<dyn Fn(&Path, &str) -> Result<(), Vec<String>> + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error("only you can do this, not an agent")]
    UserOnly,
    #[error("{0}")]
    NotReady(String),
    #[error(
        "this plan was revised {MAX_REVISIONS} times: the question in the inbox asks how to go on"
    )]
    ReviseLimit,
    #[error(transparent)]
    Orchestrator(#[from] OrchestratorError),
    #[error(transparent)]
    Planner(#[from] PlannerError),
    #[error(transparent)]
    Store(#[from] FoundryDbError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanResult {
    /// The plan is in review; the card's lines.
    Ready {
        spec: String,
        card: Vec<String>,
    },
    /// The run ended but the plan cannot be reviewed yet.
    Problems {
        spec: Option<String>,
        problems: Vec<String>,
    },
    Failed {
        failure: String,
        paths: Vec<String>,
    },
}

pub struct PlanReview<D: FoundryDb, R: AgentRunner> {
    repo: Repo<D>,
    orchestrator: Arc<Orchestrator<D>>,
    planner: Arc<Planner<D, R>>,
    sync: Arc<MarkdownSync<D>>,
    workspace: PathBuf,
    lint: Lint,
}

impl<D: FoundryDb, R: AgentRunner> PlanReview<D, R> {
    pub fn new(
        repo: Repo<D>,
        orchestrator: Arc<Orchestrator<D>>,
        planner: Arc<Planner<D, R>>,
        sync: Arc<MarkdownSync<D>>,
        workspace: PathBuf,
    ) -> Self {
        Self {
            repo,
            orchestrator,
            planner,
            sync,
            workspace,
            lint: Arc::new(crate::factory::broker::checks::lint_via_specs_py),
        }
    }

    pub fn with_lint(mut self, lint: Lint) -> Self {
        self.lint = lint;
        self
    }

    /// Plans the direction the user picked for `idea`.
    pub async fn plan(&self, idea: &str) -> Result<PlanResult, ReviewError> {
        let idea: IdeaRecord =
            self.repo.get(idea).await?.ok_or_else(|| {
                ReviewError::NotReady(format!("there is no idea {}", label(idea)))
            })?;
        let (Some(reserved), Some(chosen), IdeaStatus::Chosen) =
            (idea.spec.clone(), idea.chosen_option, idea.status)
        else {
            return Err(ReviewError::NotReady(format!(
                "{} has no direction picked",
                label(&idea.id)
            )));
        };
        let state = self.repo.factory_state().await?;
        if state.status != FactoryStatus::Planning
            || state.current_spec.as_deref() != Some(&reserved)
        {
            return Err(ReviewError::NotReady(format!(
                "the Foundry is not planning {reserved}"
            )));
        }
        let direction = idea
            .options
            .get(chosen.saturating_sub(1) as usize)
            .map(|o| o.trim_end_matches(" (recommended)").to_string())
            .unwrap_or_default();
        let outcome = self
            .planner
            .run(PlannerMode::Plan {
                idea: idea.text.clone(),
                direction,
                phase: reserved.clone(),
            })
            .await?;
        self.finish(&reserved, Vec::new(), outcome).await
    }

    /// Sends the plan under review, or one whose checks failed, back to the
    /// planner with the user's note.
    pub async fn revise(&self, note: &str, actor: &Actor) -> Result<PlanResult, ReviewError> {
        self.require_user(actor, "revise").await?;
        let note = note.trim();
        if note.is_empty() {
            return Err(ReviewError::NotReady(
                "say what to change: /revise <note>".into(),
            ));
        }
        let spec = self.current_spec().await?;
        let revisions = self.count(&spec, "plan.revised").await?;
        if revisions >= MAX_REVISIONS {
            self.ask_after_limit(&spec).await?;
            return Err(ReviewError::ReviseLimit);
        }
        // A plan whose first run failed is still under its reserved id.
        let folder = self
            .spec_dir_auto(&spec)
            .await
            .unwrap_or_else(|_| spec.clone());
        let before = self.tasks(&folder).await?;
        let plan_hash = self.plan_hash_auto(&folder).await?;
        self.orchestrator
            .apply(TransitionRequest {
                command: TransitionCommand::RevisePlan,
                actor: actor.clone(),
                correlation_id: None,
            })
            .await?;
        self.repo
            .audit(
                actor.clone(),
                "plan.revised",
                &folder,
                json!({ "note": note, "plan_hash": plan_hash, "revision": revisions + 1 }),
            )
            .await?;
        let phase = spec_number(&spec).to_string();
        let outcome = self
            .planner
            .run(PlannerMode::Revise {
                phase: folder,
                note: note.to_string(),
            })
            .await?;
        self.finish(&phase, before, outcome).await
    }

    /// Drops the plan under review. The idea it came from is rejected too.
    pub async fn reject(&self, actor: &Actor) -> Result<String, ReviewError> {
        self.require_user(actor, "reject").await?;
        let spec = self.current_spec().await?;
        self.repo
            .audit(
                actor.clone(),
                "plan.rejected",
                &spec,
                json!({ "plan_hash": self.plan_hash_auto(&spec).await? }),
            )
            .await?;
        self.orchestrator
            .apply(TransitionRequest {
                command: TransitionCommand::PivotOrReject,
                actor: actor.clone(),
                correlation_id: None,
            })
            .await?;
        let ideas: Vec<IdeaRecord> = self.repo.list().await?;
        let number = spec_number(&spec);
        for mut idea in ideas
            .into_iter()
            .filter(|i| i.status == IdeaStatus::Chosen && i.spec.as_deref() == Some(number))
        {
            idea.status = IdeaStatus::Rejected;
            self.repo.put(idea).await?;
        }
        Ok(spec)
    }

    async fn require_user(&self, actor: &Actor, command: &str) -> Result<(), ReviewError> {
        if actor.kind == ActorKind::User {
            return Ok(());
        }
        self.repo
            .audit(
                actor.clone(),
                "orchestrator.refused",
                "plan",
                json!({ "command": command, "reason": "user-only" }),
            )
            .await?;
        Err(ReviewError::UserOnly)
    }

    async fn current_spec(&self) -> Result<String, ReviewError> {
        let state = self.repo.factory_state().await?;
        match (state.status, state.current_spec) {
            (FactoryStatus::PlanReview | FactoryStatus::Planning, Some(spec)) => {
                if self.planner.is_running() {
                    Err(ReviewError::NotReady(
                        "the planner is still working on it".into(),
                    ))
                } else {
                    Ok(spec)
                }
            }
            _ => Err(ReviewError::NotReady(
                "no plan is waiting for review".into(),
            )),
        }
    }

    async fn count(&self, spec: &str, action: &str) -> Result<usize, ReviewError> {
        let number = spec_number(spec);
        let audits: Vec<AuditRecord> = self.repo.list().await?;
        Ok(audits
            .iter()
            .filter(|a| a.action == action && spec_number(&a.subject) == number)
            .count())
    }

    async fn ask_after_limit(&self, spec: &str) -> Result<(), ReviewError> {
        let id = format!("question-plan-{}-revisions", spec_number(spec));
        if self.repo.get::<QuestionRecord>(&id).await?.is_some() {
            return Ok(());
        }
        self.repo
            .put(QuestionRecord {
                id,
                sprint: None,
                task: None,
                kind: QuestionKind::Decision,
                prompt: format!(
                    "{spec} was revised {MAX_REVISIONS} times. Build it as it is with /build, \
                     reject it with /reject, or edit its files by hand?"
                ),
                options: vec![
                    "I will build it as it is".into(),
                    "I will reject it".into(),
                    "I will edit it by hand".into(),
                ],
                answer: None,
                kb_checked_paths: Vec::new(),
                kb_vagueness_reason: None,
                status: QuestionStatus::Pending,
                actor: system(),
                severity: Some(QuestionSeverity::Escalated),
                progress_pct: 0,
                resolved_at: None,
                repo_id: None,
                room_id: None,
                priority: None,
            })
            .await?;
        Ok(())
    }

    async fn tasks(&self, spec: &str) -> Result<Vec<TaskView>, ReviewError> {
        let tasks: Vec<TaskRecord> = self.repo.list().await?;
        Ok(tasks
            .iter()
            .filter(|t| t.spec.as_deref() == Some(spec))
            .map(TaskView::from)
            .collect())
    }

    /// Checks what the run wrote and, when everything passes, moves the Foundry to
    /// plan review.
    async fn finish(
        &self,
        reserved: &str,
        before: Vec<TaskView>,
        outcome: PlannerOutcome,
    ) -> Result<PlanResult, ReviewError> {
        if let Some(question) = &outcome.question {
            self.ask(reserved, question).await?;
        }
        if outcome.status != RunStatus::Success {
            return Ok(PlanResult::Failed {
                failure: outcome.failure.unwrap_or_else(|| "agent_error".into()),
                paths: outcome.outside_roots,
            });
        }
        let spec = match self.spec_dir_auto(reserved).await {
            Ok(spec) => spec,
            Err(problem) => {
                return Ok(PlanResult::Problems {
                    spec: None,
                    problems: vec![problem],
                });
            }
        };
        let mut problems = Vec::new();
        let is_store = self
            .sync
            .is_store_authority()
            .await
            .map_err(|e| ReviewError::NotReady(e.to_string()))?;
        if is_store {
            struct TempDirGuard(PathBuf);
            impl Drop for TempDirGuard {
                fn drop(&mut self) {
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
            let temp_dir =
                std::env::temp_dir().join(format!("tandem-lint-{}", uuid::Uuid::new_v4().simple()));
            crate::foundry::store::private_dir(&temp_dir)?;
            let guard = TempDirGuard(temp_dir);
            let spec_dir = guard.0.join("specs").join(&spec);
            std::fs::create_dir_all(&spec_dir)
                .map_err(|e| ReviewError::NotReady(format!("lint temp dir: {e}")))?;
            let prefix = format!("specs/{spec}/");
            let store = crate::foundry::store::documents::DocumentStore::new(self.repo.clone());
            let docs = store
                .list_prefix(&prefix, false)
                .await
                .map_err(|e| ReviewError::NotReady(e.to_string()))?;
            for doc in docs {
                if let Some(name) = doc.id.strip_prefix(&prefix)
                    && !name.contains('/')
                {
                    std::fs::write(spec_dir.join(name), doc.body.as_bytes())
                        .map_err(|e| ReviewError::NotReady(format!("lint write {name}: {e}")))?;
                }
            }
            if let Err(lint) = (self.lint)(&guard.0, &spec) {
                problems.extend(lint.into_iter().map(|p| format!("lint: {p}")));
            }
        } else if let Err(lint) = (self.lint)(&self.workspace, &spec) {
            problems.extend(lint.into_iter().map(|p| format!("lint: {p}")));
        }
        let manifest_result = if is_store {
            match self
                .sync
                .read_doc_text(&format!("specs/{spec}/{MANIFEST_FILE}"))
                .await
            {
                Ok(Some(text)) => parse_manifest(&text),
                Ok(None) => Err(format!("there is no {MANIFEST_FILE}")),
                Err(error) => Err(error.to_string()),
            }
        } else {
            read_manifest(&self.workspace.join("specs").join(&spec))
        };
        match (self.sync.spec_tasks_auto(&spec).await, manifest_result) {
            (Ok(tasks), Ok(manifest)) => problems.extend(
                check_manifest(&manifest, &tasks, |p| self.sync.safe_owned_path(p))
                    .into_iter()
                    .map(|p| format!("{MANIFEST_FILE}: {p}")),
            ),
            (Err(error), _) => problems.push(format!("task files: {error}")),
            (_, Err(error)) => problems.push(format!("{MANIFEST_FILE}: {error}")),
        }
        if problems.is_empty() {
            let report = self
                .sync
                .sync_all()
                .await
                .map_err(|e| ReviewError::NotReady(e.to_string()))?;
            let prefix = format!("specs/{spec}/");
            problems.extend(
                report
                    .rejected
                    .iter()
                    .filter(|(path, _)| {
                        path.starts_with(&prefix) || *path == format!("specs/{spec}")
                    })
                    .map(|(path, error)| format!("sync: {path}: {error}")),
            );
        }
        for question in self.open_questions_auto(&spec).await? {
            self.ask(&spec, &question).await?;
        }
        if !problems.is_empty() {
            problems.truncate(MAX_PROBLEMS);
            return Ok(PlanResult::Problems {
                spec: Some(spec),
                problems,
            });
        }
        self.orchestrator
            .apply_with(
                TransitionRequest {
                    command: TransitionCommand::PlanningFinished,
                    actor: system(),
                    correlation_id: None,
                },
                StateEffect::PlannedSpec(spec.clone()),
            )
            .await?;
        self.mark_reviewed(&spec).await?;
        let after = self.tasks(&spec).await?;
        let changes = plan_diff::diff(&before, &after);
        Ok(PlanResult::Ready {
            card: plan_diff::card(&spec, after.len(), &changes, CARD_CHANGES),
            spec,
        })
    }

    /// The one folder `specs/p-NNN-*` for the reserved `p-NNN` (store or disk).
    async fn spec_dir_auto(&self, reserved: &str) -> Result<String, String> {
        let number = spec_number(reserved);
        let prefix = format!("{number}-");
        let found = self
            .sync
            .spec_dirs_with_prefix(&prefix)
            .await
            .map_err(|e| e.to_string())?;
        match found.as_slice() {
            [one] => Ok(one.clone()),
            [] => Err(format!("the planner wrote no specs/{number}-… folder")),
            many => Err(format!(
                "there are several {number} folders: {}",
                many.join(", ")
            )),
        }
    }

    /// The bullets under `## Open Questions` in the plan, without placeholders.
    async fn open_questions_auto(&self, spec: &str) -> Result<Vec<String>, ReviewError> {
        let doc_id = format!("specs/{spec}/impl.md");
        let text = if self
            .sync
            .is_store_authority()
            .await
            .map_err(|e| ReviewError::NotReady(e.to_string()))?
        {
            self.sync
                .read_doc_text(&doc_id)
                .await
                .map_err(|e| ReviewError::NotReady(e.to_string()))?
                .filter(|t| t.len() as u64 <= MAX_PLAN_BYTES)
        } else {
            let path = self.workspace.join("specs").join(spec).join("impl.md");
            let plain = std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.file_type().is_file() && m.len() <= MAX_PLAN_BYTES);
            plain.then(|| std::fs::read_to_string(&path).ok()).flatten()
        };
        let Some(text) = text else {
            return Ok(Vec::new());
        };
        Ok(text
            .lines()
            .map(str::trim)
            .skip_while(|l| !l.eq_ignore_ascii_case("## open questions"))
            .skip(1)
            .take_while(|l| !l.starts_with("## "))
            .filter_map(|l| l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")))
            .map(str::trim)
            .filter(|q| {
                !q.is_empty()
                    && !q.starts_with('[')
                    && !q.eq_ignore_ascii_case("none")
                    && !q.eq_ignore_ascii_case("none.")
            })
            .take(MAX_OPEN_QUESTIONS)
            .map(|q| q.chars().take(MAX_QUESTION_CHARS).collect())
            .collect())
    }

    /// A question card from the planner, once per question text.
    async fn ask(&self, spec: &str, prompt: &str) -> Result<(), ReviewError> {
        let digest = Sha256::digest(prompt.as_bytes());
        let id = format!(
            "question-plan-{}-{:x}",
            spec_number(spec),
            u64::from_be_bytes(digest[..8].try_into().unwrap_or_default())
        );
        if self.repo.get::<QuestionRecord>(&id).await?.is_some() {
            return Ok(());
        }
        self.repo
            .put(QuestionRecord {
                id,
                sprint: None,
                task: None,
                kind: QuestionKind::Decision,
                prompt: format!("{spec}: {prompt}"),
                options: Vec::new(),
                answer: None,
                kb_checked_paths: Vec::new(),
                kb_vagueness_reason: None,
                status: QuestionStatus::Pending,
                actor: Actor {
                    kind: ActorKind::Agent,
                    id: "planner".into(),
                },
                severity: Some(QuestionSeverity::Escalated),
                progress_pct: 0,
                resolved_at: None,
                repo_id: None,
                room_id: None,
                priority: None,
            })
            .await?;
        Ok(())
    }

    /// A SHA-256 over the plan's files (store or disk), for the audit log.
    async fn plan_hash_auto(&self, spec: &str) -> Result<String, ReviewError> {
        if self
            .sync
            .is_store_authority()
            .await
            .map_err(|e| ReviewError::NotReady(e.to_string()))?
        {
            let files = self
                .sync
                .stored_plan_hashes(spec)
                .await
                .map_err(|e| ReviewError::NotReady(e.to_string()))?;
            return Ok(files_hash(&files));
        }
        Ok(files_hash(&plan_files(&self.workspace, spec)))
    }

    /// Records the plan's files as the version the user reviews, numbered so the
    /// latest review is known without relying on timestamps.
    pub async fn mark_reviewed(&self, spec: &str) -> Result<(), ReviewError> {
        let audits: Vec<AuditRecord> = self.repo.list().await?;
        let review = audits
            .iter()
            .filter(|a| a.action == "plan.ready" && a.subject == spec)
            .count()
            + 1;
        let is_store = self
            .sync
            .is_store_authority()
            .await
            .map_err(|e| ReviewError::NotReady(e.to_string()))?;
        let files = if is_store {
            self.sync
                .stored_plan_hashes(spec)
                .await
                .map_err(|e| ReviewError::NotReady(e.to_string()))?
        } else {
            plan_files(&self.workspace, spec)
        };
        let tasks = self.tasks(spec).await?.len();
        // Each digest sits under a `sha256` key, which the audit scrubber keeps.
        let listed: Vec<Value> = files
            .iter()
            .map(|(name, sha256)| json!({ "name": name, "sha256": sha256 }))
            .collect();
        let mut details = json!({ "plan_hash": files_hash(&files), "tasks": tasks, "files": listed, "review": review });
        if is_store && let Ok(revisions) = self.sync.stored_plan_revisions(spec).await {
            details["revisions"] = json!(revisions);
        }
        self.repo
            .audit(system(), "plan.ready", spec, details)
            .await?;
        Ok(())
    }
}

/// The SHA-256 of every plan file of `spec`, by name: `impl.md`, the `t-###.md`
/// task files and `tasks.json`, or the one file of a flat spec. Links are skipped.
pub fn plan_files(workspace: &Path, spec: &str) -> BTreeMap<String, String> {
    let specs = workspace.join("specs");
    let digest = |path: &Path| {
        std::fs::read(path)
            .ok()
            .map(|b| format!("{:x}", Sha256::digest(&b)))
    };
    let plain =
        |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file());
    let flat = specs.join(format!("{spec}.md"));
    if plain(&flat) {
        return digest(&flat)
            .map(|d| BTreeMap::from([(format!("{spec}.md"), d)]))
            .unwrap_or_default();
    }
    let dir = specs.join(spec);
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
        return BTreeMap::new();
    }
    let is_plan_file = |name: &str| {
        name == "impl.md"
            || name == MANIFEST_FILE
            || name
                .strip_prefix("t-")
                .and_then(|n| n.strip_suffix(".md"))
                .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
    };
    std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| is_plan_file(name))
                .filter_map(|name| digest(&dir.join(&name)).map(|d| (name, d)))
                .collect()
        })
        .unwrap_or_default()
}

/// One SHA-256 over the names and digests in `files`.
pub fn files_hash(files: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (name, digest) in files {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: "planning".into(),
    }
}

/// `p-003` for `p-003-agent-workspace` or `p-003`.
fn spec_number(spec: &str) -> &str {
    let digits = spec.strip_prefix("p-").map_or(0, |rest| {
        rest.bytes().take_while(u8::is_ascii_digit).count()
    });
    if digits >= 3 {
        &spec[..2 + digits]
    } else {
        spec
    }
}
