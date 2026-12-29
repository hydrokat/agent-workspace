//! Idea intake: ideas wait in a queue, the planner assesses them one at a time,
//! and the user picks a direction from the report (Gate 1).
//!
//! A report is read only from its fixed headings. One that does not parse is held
//! for the user to retry; a choice is never guessed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::contract;
use super::planner::{Planner, PlannerError, PlannerMode};
use super::state_machine::{OrchestratorError, TransitionCommand};
use super::{Orchestrator, TransitionRequest};
use crate::foundry::runner::{AgentRunner, RunStatus};
use crate::foundry::store::models::{Actor, ActorKind, FactoryStatus, IdeaRecord, IdeaStatus};
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError};

/// The last option of every card.
pub const REJECT_OPTION: &str = "Reject the idea";
const FEASIBILITY_DIR: &str = "specs/feasibility";
const MAX_REPORT_BYTES: u64 = 256 * 1024;
const MAX_OPTIONS: usize = 8;
const MAX_RISKS: usize = 3;
const MAX_FIELD_CHARS: usize = 200;
const MAX_TITLE_CHARS: usize = 80;
const MAX_IDEA_CHARS: usize = 8_000;
const MAX_NOTE_CHARS: usize = 2_000;
const VERDICTS: &[&str] = &[
    "feasible",
    "feasible-with-caveats",
    "needs-spike",
    "not-feasible",
];
const EFFORTS: &[&str] = &["S", "M", "L", "XL"];

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    #[error("only you can do this, not an agent")]
    UserOnly,
    #[error("there is no idea {0}")]
    NotFound(String),
    #[error("{0} is not waiting for a choice")]
    NotWaiting(String),
    #[error("{0:?} is not one of the options")]
    NotAChoice(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Orchestrator(#[from] OrchestratorError),
    #[error(transparent)]
    Planner(#[from] PlannerError),
    #[error(transparent)]
    Store(#[from] FoundryDbError),
}

/// What one feasibility run came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assessment {
    Ready { idea: String },
    Unreadable { idea: String, reason: String },
    Failed { idea: String, failure: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Planned { idea: String, spec: String },
    Rejected { idea: String },
}

/// The parts of a feasibility report the card shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub verdict: String,
    pub effort: String,
    pub risks: Vec<String>,
    /// The approaches, the recommended one first and marked.
    pub options: Vec<String>,
}

/// `I#3` for `idea-3`.
pub fn label(id: &str) -> String {
    match id.strip_prefix("idea-") {
        Some(n) => format!("I#{n}"),
        None => id.to_string(),
    }
}

/// `idea-3` for `I#3`, `i#3`, `#3`, `3` or `idea-3`.
pub fn idea_id(reference: &str) -> Option<String> {
    let reference = reference.trim();
    let digits = reference
        .strip_prefix("idea-")
        .or_else(|| reference.strip_prefix("I#"))
        .or_else(|| reference.strip_prefix("i#"))
        .or_else(|| reference.strip_prefix('#'))
        .unwrap_or(reference);
    if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    Some(format!("idea-{n}"))
}

/// Reads a report written from the `feasibility` skill's template.
pub fn parse_report(text: &str) -> Result<Report, String> {
    let machine = text
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("<!-- feasibility:")?
                .strip_suffix("-->")
                .map(str::trim)
        })
        .ok_or("the report has no `<!-- feasibility: … -->` line")?;
    let machine: Value =
        serde_json::from_str(machine).map_err(|_| "the `feasibility` line is not JSON")?;
    let kind = machine["verdict"].as_str().unwrap_or_default();
    if !VERDICTS.contains(&kind) {
        return Err(format!("the verdict {kind:?} is not one the skill uses"));
    }
    let letter = machine["effort"].as_str().unwrap_or_default();
    if !EFFORTS.contains(&letter) {
        return Err(format!("the effort {letter:?} is not S, M, L or XL"));
    }
    let verdict = bold_field(text, "Verdict").unwrap_or_else(|| kind.replace('-', " "));
    let effort = bold_field(text, "Effort").unwrap_or_else(|| letter.to_string());

    let mut approaches: Vec<(bool, String)> = section(text, "Approaches")
        .filter(|line| line.starts_with('|'))
        .filter_map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            let (label, approach) = (*cells.first()?, *cells.get(1)?);
            let header = approach.eq_ignore_ascii_case("approach");
            let rule = approach.chars().all(|c| c == '-' || c == ':');
            (!label.is_empty()
                && !approach.is_empty()
                && !header
                && !rule
                && !placeholder(approach))
            .then(|| {
                (
                    label.to_ascii_lowercase().contains("recommended"),
                    short(approach),
                )
            })
        })
        .take(MAX_OPTIONS)
        .collect();
    if approaches.is_empty() {
        return Err("the report lists no approaches".into());
    }
    approaches.sort_by_key(|(recommended, _)| !recommended);
    let options = approaches
        .into_iter()
        .map(|(recommended, approach)| {
            if recommended {
                format!("{approach} (recommended)")
            } else {
                approach
            }
        })
        .collect();
    let risks = section(text, "Risks & regressions")
        .filter_map(|line| line.strip_prefix("- "))
        .filter(|risk| !placeholder(risk))
        .take(MAX_RISKS)
        .map(short)
        .collect();
    Ok(Report {
        verdict,
        effort,
        risks,
        options,
    })
}

fn placeholder(text: &str) -> bool {
    text.trim_start().starts_with('[')
}

fn short(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_FIELD_CHARS {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MAX_FIELD_CHARS - 1).collect();
    cut.push('…');
    cut
}

fn bold_field(text: &str, name: &str) -> Option<String> {
    let prefix = format!("**{name}**:");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(prefix.as_str()))
        .map(short)
        .filter(|value| !value.is_empty() && !placeholder(value))
}

/// The lines under `## {heading}`, up to the next heading.
fn section<'a>(text: &'a str, heading: &str) -> impl Iterator<Item = &'a str> {
    let title = format!("## {heading}");
    text.lines()
        .map(str::trim)
        .skip_while(move |line| *line != title)
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
}

pub struct IdeaIntake<D: FoundryDb, R: AgentRunner> {
    repo: Repo<D>,
    orchestrator: Arc<Orchestrator<D>>,
    planner: Arc<Planner<D, R>>,
    workspace: PathBuf,
    draining: AtomicBool,
    /// Ideas whose last run failed, which wait for the user's retry.
    held: Mutex<BTreeSet<String>>,
    picking: tokio::sync::Mutex<()>,
}

impl<D: FoundryDb, R: AgentRunner> IdeaIntake<D, R> {
    pub fn new(
        repo: Repo<D>,
        orchestrator: Arc<Orchestrator<D>>,
        planner: Arc<Planner<D, R>>,
        workspace: PathBuf,
    ) -> Self {
        Self {
            repo,
            orchestrator,
            planner,
            workspace,
            draining: AtomicBool::new(false),
            held: Mutex::new(BTreeSet::new()),
            picking: tokio::sync::Mutex::new(()),
        }
    }

    pub fn planner(&self) -> &Arc<Planner<D, R>> {
        &self.planner
    }

    /// Stores the idea and queues it. The Foundry moves to idea intake when it is
    /// idle; otherwise the idea waits for the current work.
    pub async fn submit(&self, text: &str, actor: &Actor) -> Result<IdeaRecord, IntakeError> {
        self.require_user(actor, "idea", None).await?;
        let text = text.trim();
        if text.is_empty() || text.chars().count() > MAX_IDEA_CHARS {
            return Err(IntakeError::Invalid(format!(
                "an idea is 1 to {MAX_IDEA_CHARS} characters"
            )));
        }
        let ideas: Vec<IdeaRecord> = self.repo.list().await?;
        let next = ideas
            .iter()
            .filter_map(|i| number(&i.id))
            .max()
            .unwrap_or(0)
            + 1;
        let title = text.lines().next().unwrap_or(text);
        let record = IdeaRecord {
            id: format!("idea-{next}"),
            title: short_to(title, MAX_TITLE_CHARS),
            text: text.to_string(),
            status: IdeaStatus::Inbox,
            feasibility_path: None,
            verdict: None,
            effort: None,
            risks: Vec::new(),
            options: Vec::new(),
            chosen_option: None,
            spec: None,
            actor: actor.clone(),
            created_at: unix_now(),
            sprint: None,
            task_ids: Vec::new(),
            comments: Vec::new(),
        };
        self.repo.put(record.clone()).await?;
        self.repo
            .audit(actor.clone(), "idea.received", &record.id, json!({}))
            .await?;
        let status = self.repo.factory_state().await?.status;
        if matches!(status, FactoryStatus::Idle | FactoryStatus::IdeaIntake) {
            self.orchestrator
                .apply(TransitionRequest {
                    command: TransitionCommand::IdeaReceived,
                    actor: actor.clone(),
                    correlation_id: None,
                })
                .await?;
        }
        Ok(record)
    }

    /// Assesses queued ideas in order until none is left. Returns nothing when
    /// another drain is already doing it.
    pub async fn drain(&self) -> Result<Vec<Assessment>, IntakeError> {
        if self
            .draining
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(Vec::new());
        }
        let _draining = Flag(&self.draining);
        self.requeue_stale().await?;
        let mut done = Vec::new();
        while let Some(idea) = self.next_queued().await? {
            match self.assess(idea).await? {
                Some(assessment) => done.push(assessment),
                None => break,
            }
        }
        Ok(done)
    }

    /// Queues an idea that was held after a failed or unreadable run.
    pub async fn retry(&self, reference: &str, actor: &Actor) -> Result<IdeaRecord, IntakeError> {
        let idea = self.find(reference).await?;
        self.require_user(actor, "retry", Some(&idea.id)).await?;
        if idea.status != IdeaStatus::Inbox {
            return Err(IntakeError::NotWaiting(label(&idea.id)));
        }
        lock(&self.held).remove(&idea.id);
        self.repo
            .audit(actor.clone(), "idea.retry", &idea.id, json!({}))
            .await?;
        Ok(idea)
    }

    /// Records the user's note on an idea that waits for a choice.
    pub async fn note(
        &self,
        reference: &str,
        note: &str,
        actor: &Actor,
    ) -> Result<(), IntakeError> {
        let idea = self.find(reference).await?;
        self.require_user(actor, "note", Some(&idea.id)).await?;
        let note = note.trim();
        if note.is_empty() || note.chars().count() > MAX_NOTE_CHARS {
            return Err(IntakeError::Invalid(format!(
                "a note is 1 to {MAX_NOTE_CHARS} characters"
            )));
        }
        self.repo
            .audit(
                actor.clone(),
                "idea.note",
                &idea.id,
                json!({ "note": note }),
            )
            .await?;
        Ok(())
    }

    /// The user's pick on a card (Gate 1). The last option rejects the idea; any
    /// other reserves the next phase id and starts planning.
    pub async fn choose(
        &self,
        reference: &str,
        selected: &str,
        actor: &Actor,
    ) -> Result<Choice, IntakeError> {
        let _picking = self.picking.lock().await;
        let mut idea = self.find(reference).await?;
        self.require_user(actor, "choose", Some(&idea.id)).await?;
        if idea.status != IdeaStatus::Assessed {
            return Err(IntakeError::NotWaiting(label(&idea.id)));
        }
        let option = contract::choose(&idea.options, selected)
            .map_err(|_| IntakeError::NotAChoice(short(selected)))?
            .to_string();
        let position = idea.options.iter().position(|o| *o == option).unwrap_or(0) as u32 + 1;
        if option == REJECT_OPTION {
            idea.status = IdeaStatus::Rejected;
            idea.chosen_option = Some(position);
            self.repo.put(idea.clone()).await?;
            self.repo
                .audit(
                    actor.clone(),
                    "idea.rejected",
                    &idea.id,
                    json!({ "option": option }),
                )
                .await?;
            return Ok(Choice::Rejected { idea: idea.id });
        }
        let spec = self.next_phase().await?;
        self.orchestrator
            .apply(TransitionRequest {
                command: TransitionCommand::ReadyForPlanning { spec: spec.clone() },
                actor: actor.clone(),
                correlation_id: None,
            })
            .await?;
        idea.status = IdeaStatus::Chosen;
        idea.chosen_option = Some(position);
        idea.spec = Some(spec.clone());
        self.repo.put(idea.clone()).await?;
        self.repo
            .audit(
                actor.clone(),
                "idea.chosen",
                &idea.id,
                json!({ "option": option, "spec": spec }),
            )
            .await?;
        Ok(Choice::Planned {
            idea: idea.id,
            spec,
        })
    }

    /// The phase id the next pick would reserve: one past every phase folder (by
    /// the rules of `specs.py next-phase`) and every id already reserved.
    pub async fn next_phase(&self) -> Result<String, IntakeError> {
        let ideas: Vec<IdeaRecord> = self.repo.list().await?;
        let reserved = ideas
            .iter()
            .filter_map(|i| i.spec.as_deref())
            .filter_map(phase_number);
        use crate::foundry::store::models::{
            WORKSPACE_META_ID, WorkspaceAuthority, WorkspaceMetaRecord,
        };
        let is_store = matches!(
            self.repo
                .get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
                .await?
                .map(|m| m.authority),
            Some(WorkspaceAuthority::Store)
        );
        let folders: Vec<u32> = if is_store {
            Vec::new()
        } else {
            let specs = self.workspace.join("specs");
            if std::fs::symlink_metadata(&specs).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(IntakeError::Invalid("specs/ is a symlink".into()));
            }
            std::fs::read_dir(&specs)
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                        .filter_map(|e| phase_number(&e.file_name().to_string_lossy()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let stored: Vec<u32> = if is_store {
            crate::foundry::store::documents::DocumentStore::new(self.repo.clone())
                .list_prefix("specs/", false)
                .await
                .map_err(|e| IntakeError::Invalid(e.to_string()))?
                .into_iter()
                .filter_map(|d| {
                    d.id.strip_prefix("specs/")
                        .and_then(|rest| rest.split_once('/').map(|(dir, _)| dir))
                        .and_then(phase_number)
                })
                .collect()
        } else {
            Vec::new()
        };
        let next = folders
            .into_iter()
            .chain(stored)
            .chain(reserved)
            .max()
            .unwrap_or(0)
            + 1;
        Ok(format!("p-{next:03}"))
    }

    async fn find(&self, reference: &str) -> Result<IdeaRecord, IntakeError> {
        let id = idea_id(reference).ok_or_else(|| IntakeError::NotFound(short(reference)))?;
        self.repo
            .get(&id)
            .await?
            .ok_or_else(|| IntakeError::NotFound(label(&id)))
    }

    async fn require_user(
        &self,
        actor: &Actor,
        command: &str,
        idea: Option<&str>,
    ) -> Result<(), IntakeError> {
        if actor.kind == ActorKind::User {
            return Ok(());
        }
        self.repo
            .audit(
                actor.clone(),
                "orchestrator.refused",
                idea.unwrap_or("idea"),
                json!({ "command": command, "reason": "user-only" }),
            )
            .await?;
        Err(IntakeError::UserOnly)
    }

    /// Only a drain assesses, and this one holds the flag, so an idea still
    /// marked as being assessed was left by a run that never finished.
    async fn requeue_stale(&self) -> Result<(), IntakeError> {
        let ideas: Vec<IdeaRecord> = self.repo.list().await?;
        for mut idea in ideas
            .into_iter()
            .filter(|i| i.status == IdeaStatus::Assessing)
        {
            idea.status = IdeaStatus::Inbox;
            self.repo.put(idea).await?;
        }
        Ok(())
    }

    async fn next_queued(&self) -> Result<Option<IdeaRecord>, IntakeError> {
        let held = lock(&self.held).clone();
        let mut ideas: Vec<IdeaRecord> = self.repo.list().await?;
        ideas.retain(|i| i.status == IdeaStatus::Inbox && !held.contains(&i.id));
        Ok(ideas
            .into_iter()
            .min_by_key(|i| number(&i.id).unwrap_or(u32::MAX)))
    }

    /// Runs one feasibility assessment. `None` when the planner is busy, so the
    /// idea stays queued.
    async fn assess(&self, mut idea: IdeaRecord) -> Result<Option<Assessment>, IntakeError> {
        let before = reports(&self.workspace);
        idea.status = IdeaStatus::Assessing;
        self.repo.put(idea.clone()).await?;
        let outcome = self
            .planner
            .run(PlannerMode::Feasibility {
                idea: idea.text.clone(),
            })
            .await;
        let failure = match outcome {
            Err(PlannerError::Busy) => {
                idea.status = IdeaStatus::Inbox;
                self.repo.put(idea).await?;
                return Ok(None);
            }
            Err(error) => Some(error.to_string()),
            Ok(outcome) if outcome.status != RunStatus::Success => {
                Some(outcome.failure.unwrap_or_else(|| "agent_error".into()))
            }
            Ok(outcome) => {
                return self
                    .read_report(idea, &before, outcome.summary.as_deref())
                    .await
                    .map(Some);
            }
        };
        let failure = failure.unwrap_or_default();
        self.hold(&mut idea).await?;
        self.repo
            .audit(
                Actor {
                    kind: ActorKind::System,
                    id: "intake".into(),
                },
                "idea.assessment_failed",
                &idea.id,
                json!({ "failure": failure }),
            )
            .await?;
        Ok(Some(Assessment::Failed {
            idea: idea.id,
            failure,
        }))
    }

    async fn read_report(
        &self,
        mut idea: IdeaRecord,
        before: &BTreeSet<String>,
        summary: Option<&str>,
    ) -> Result<Assessment, IntakeError> {
        let parsed = new_report(&self.workspace, before, summary)
            .and_then(|(path, text)| parse_report(&text).map(|report| (path, report)));
        match parsed {
            Ok((path, report)) => {
                idea.status = IdeaStatus::Assessed;
                idea.feasibility_path = Some(path);
                idea.verdict = Some(report.verdict);
                idea.effort = Some(report.effort);
                idea.risks = report.risks;
                idea.options = report.options;
                idea.options.push(REJECT_OPTION.to_string());
                self.repo.put(idea.clone()).await?;
                Ok(Assessment::Ready { idea: idea.id })
            }
            Err(reason) => {
                self.hold(&mut idea).await?;
                self.repo
                    .audit(
                        Actor {
                            kind: ActorKind::System,
                            id: "intake".into(),
                        },
                        "idea.unreadable",
                        &idea.id,
                        json!({ "reason": reason }),
                    )
                    .await?;
                Ok(Assessment::Unreadable {
                    idea: idea.id,
                    reason,
                })
            }
        }
    }

    async fn hold(&self, idea: &mut IdeaRecord) -> Result<(), IntakeError> {
        lock(&self.held).insert(idea.id.clone());
        idea.status = IdeaStatus::Inbox;
        self.repo.put(idea.clone()).await?;
        Ok(())
    }
}

struct Flag<'a>(&'a AtomicBool);

impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn number(id: &str) -> Option<u32> {
    id.strip_prefix("idea-")?.parse().ok()
}

/// The number of `p-012-name`, `p-012` or the legacy `phase-012`.
fn phase_number(name: &str) -> Option<u32> {
    let rest = name
        .strip_prefix("p-")
        .or_else(|| name.strip_prefix("phase-"))?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let tail = &rest[digits.len()..];
    let valid_tail = tail.is_empty()
        || tail.strip_prefix('-').is_some_and(|slug| {
            !slug.is_empty()
                && slug
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    (digits.len() == 3 && valid_tail)
        .then(|| digits.parse().ok())
        .flatten()
}

fn short_to(text: &str, cap: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(cap - 1).collect();
    cut.push('…');
    cut
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The names of the reports in `specs/feasibility/`.
fn reports(workspace: &Path) -> BTreeSet<String> {
    std::fs::read_dir(workspace.join(FEASIBILITY_DIR))
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".md"))
                .collect()
        })
        .unwrap_or_default()
}

/// The report the run wrote: a new regular `.md` file directly in
/// `specs/feasibility/`, the one the summary names when there are several.
fn new_report(
    workspace: &Path,
    before: &BTreeSet<String>,
    summary: Option<&str>,
) -> Result<(String, String), String> {
    let folder = workspace.join(FEASIBILITY_DIR);
    if std::fs::symlink_metadata(&folder).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("{FEASIBILITY_DIR} is a link"));
    }
    let new: Vec<String> = reports(workspace).difference(before).cloned().collect();
    let named = summary.and_then(|summary| {
        new.iter()
            .find(|name| summary.contains(&format!("{FEASIBILITY_DIR}/{name}")))
    });
    let name = match (named, new.as_slice()) {
        (Some(name), _) => name.clone(),
        (None, [only]) => only.clone(),
        (None, []) => return Err(format!("the run wrote no report in {FEASIBILITY_DIR}/")),
        (None, _) => return Err("the run wrote several reports and named none".into()),
    };
    let path = folder.join(&name);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| format!("{name} is gone"))?;
    if !meta.file_type().is_file() {
        return Err(format!("{name} is not a plain file"));
    }
    if meta.len() > MAX_REPORT_BYTES {
        return Err(format!("{name} is larger than {MAX_REPORT_BYTES} bytes"));
    }
    let text =
        std::fs::read_to_string(&path).map_err(|_| format!("{name} is not readable text"))?;
    Ok((format!("{FEASIBILITY_DIR}/{name}"), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idea_references() {
        for (reference, id) in [
            ("I#3", "idea-3"),
            ("i#3", "idea-3"),
            ("#3", "idea-3"),
            ("3", "idea-3"),
            ("idea-03", "idea-3"),
        ] {
            assert_eq!(idea_id(reference).as_deref(), Some(id), "{reference}");
        }
        for bad in ["", "I#", "I#x", "idea-../1", "1234567890"] {
            assert_eq!(idea_id(bad), None, "{bad}");
        }
        assert_eq!(label("idea-3"), "I#3");
    }

    #[test]
    fn phase_numbers_follow_the_specs_script() {
        assert_eq!(phase_number("p-012-agent-workspace"), Some(12));
        assert_eq!(phase_number("p-012"), Some(12));
        assert_eq!(phase_number("phase-007"), Some(7));
        for other in [
            "p-12-x",
            "p-0123-x",
            "p-012-",
            "p-012_x",
            "compiled",
            "feasibility",
        ] {
            assert_eq!(phase_number(other), None, "{other}");
        }
    }
}
