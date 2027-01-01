//! Opens one spec, task, sprint or idea for the reading window, and saves it only
//! while it is still the version that was opened.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::data::{
    FEASIBILITY_PREFIX, IDEA_PREFIX, comment_stored, current_timestamp, save_comment,
    stated_verdict, user, valid_planning_doc_id,
};
use crate::factory::redact::{RedactContext, redact};
use crate::factory::store::write_atomic;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentError, DocumentStore, ExpectedRevision, validate_doc_id,
};
use crate::foundry::store::models::{
    Actor, AuditRecord, DocumentMediaType, IdeaComment, IdeaRecord, MAX_COMMENT_TEXT,
    MAX_COMMENTS_PER_IDEA, MAX_IDEA_TEXT, MAX_IDEA_TITLE, Record, SpecRecord, SprintRecord,
    TaskRecord,
};
use crate::foundry::store::repo::{Repo, sha256_hex};
use crate::foundry::store::{FoundryDb, MAX_DOCUMENT_BYTES};
use crate::planning::sprints::parse_sprint_md;
use crate::sanitize::clean;
use crate::sources::planning::database_is_in_charge;
use crate::ui::reader::{Editable, ReaderDoc};

const MAX_TASK_TITLE: usize = 200;
const HIDDEN_SECRETS: &str = "It has parts that look like secrets, which are hidden here.";
const CONTROL_CHARACTERS: &str = "It has control characters that would be lost.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextTarget {
    Spec(String),
    Sprint(String),
    Task(String),
    Idea(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved(ReaderDoc),
    /// Nothing was written. This is the version that is there now.
    Conflict(ReaderDoc),
}

fn text_of(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// What is shown of a text, and whether it may be edited: only when the whole
/// text is shown as it is, so that a save cannot lose a hidden part.
fn shown(raw: &str, editable: Editable) -> (String, Editable) {
    let cleaned = clean(raw);
    let safe = redact(&cleaned, &RedactContext::from_env());
    if safe.replacements() > 0 {
        return (safe.into_string(), Editable::No(HIDDEN_SECRETS.into()));
    }
    if cleaned != raw.replace("\r\n", "\n") {
        return (cleaned, Editable::No(CONTROL_CHARACTERS.into()));
    }
    (cleaned, editable)
}

/// The status a task or sprint document states for itself.
fn stated_status(doc_id: &str, body: &str) -> Option<String> {
    if doc_id.ends_with("/sprint.md") {
        let id = doc_id.split('/').nth(1).unwrap_or_default();
        return Some(parse_sprint_md(id, body, Vec::new()).status).filter(|s| !s.is_empty());
    }
    let mut lines = body.lines().skip_while(|l| l.trim() != "## Status").skip(1);
    lines
        .find(|l| !l.trim().is_empty())
        .and_then(|l| l.trim().strip_prefix("- ["))
        .and_then(|l| l.split_once("] "))
        .map(|(_, status)| status.trim().to_string())
}

fn document(doc_id: &str, raw: &str, version: String, label: &str) -> ReaderDoc {
    let (body, editable) = shown(raw, Editable::Body);
    let kind = if doc_id.starts_with("sprints/") {
        "SPRINT"
    } else if doc_id.ends_with("/impl.md") {
        "SPEC"
    } else if doc_id.starts_with(FEASIBILITY_PREFIX) {
        "FEASIBILITY"
    } else {
        "TASK"
    };
    let name = doc_id
        .trim_start_matches(FEASIBILITY_PREFIX)
        .trim_start_matches("specs/")
        .trim_start_matches("sprints/")
        .trim_end_matches(".md")
        .trim_end_matches("/impl")
        .trim_end_matches("/sprint");
    let status = stated_status(doc_id, &body).map_or(String::new(), |s| format!(" · {s}"));
    ReaderDoc {
        heading: format!("{kind} {name}{status} · {label}"),
        title: String::new(),
        body,
        comments: Vec::new(),
        editable,
        no_comments: None,
        save_warning: None,
        version,
    }
}

fn check_id(doc_id: &str) -> Result<(), String> {
    validate_doc_id(doc_id).map_err(text_of)?;
    if valid_planning_doc_id(doc_id) && doc_id.ends_with(".md") {
        return Ok(());
    }
    Err(format!("Refusing to open {doc_id}: it is not a plan."))
}

/// Line breaks as `original` has them, for a text that was edited with `\n`.
fn with_line_breaks_of(original: &str, body: &str) -> String {
    if original.contains("\r\n") {
        body.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        body.to_string()
    }
}

fn check_size(body: &str) -> Result<(), String> {
    if body.len() > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "The text is larger than {MAX_DOCUMENT_BYTES} bytes."
        ));
    }
    Ok(())
}

/// The file of a plan, which must be a regular file reached through no link.
fn plan_file(workspace: &Path, doc_id: &str) -> Result<PathBuf, String> {
    check_id(doc_id)?;
    let mut path = workspace.to_path_buf();
    for part in doc_id.split('/') {
        path.push(part);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{doc_id}: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("Refusing to follow the link at {doc_id}."));
        }
    }
    if !path.is_file() {
        return Err(format!("{doc_id} is not a file."));
    }
    Ok(path)
}

pub fn open_file(workspace: &Path, doc_id: &str) -> Result<ReaderDoc, String> {
    let raw = std::fs::read_to_string(plan_file(workspace, doc_id)?).map_err(text_of)?;
    check_size(&raw)?;
    Ok(document(
        doc_id,
        &raw,
        sha256_hex(raw.as_bytes()),
        "workspace file",
    ))
}

pub fn save_file(
    workspace: &Path,
    doc_id: &str,
    body: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    let path = plan_file(workspace, doc_id)?;
    let current = std::fs::read_to_string(&path).map_err(text_of)?;
    if sha256_hex(current.as_bytes()) != version {
        return open_file(workspace, doc_id).map(SaveOutcome::Conflict);
    }
    let body = with_line_breaks_of(&current, body);
    check_size(&body)?;
    write_atomic(&path, body.as_bytes()).map_err(text_of)?;
    open_file(workspace, doc_id).map(SaveOutcome::Saved)
}

pub async fn open_stored<D: FoundryDb>(repo: &Repo<D>, doc_id: &str) -> Result<ReaderDoc, String> {
    if let Some(id) = doc_id.strip_prefix(IDEA_PREFIX) {
        return Ok(idea_doc(&find::<D, IdeaRecord>(repo, id).await?));
    }
    check_id(doc_id)?;
    let record = DocumentStore::new(repo.clone())
        .get(doc_id)
        .await
        .map_err(text_of)?
        .ok_or_else(|| format!("{doc_id} is not in the store."))?;
    let revision = record.revision.to_string();
    let label = format!("rev {revision}");
    let mut doc = document(doc_id, &record.body, revision, &label);
    doc.save_warning = review_warning(repo, doc_id).await?;
    Ok(doc)
}

pub async fn save_stored<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
    body: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    check_id(doc_id)?;
    let revision: u64 = version.parse().map_err(text_of)?;
    let store = DocumentStore::new(repo.clone());
    let current = store
        .get(doc_id)
        .await
        .map_err(text_of)?
        .ok_or_else(|| format!("{doc_id} is no longer in the store."))?;
    if doc_id.starts_with(FEASIBILITY_PREFIX)
        && revision == current.revision
        && stated_verdict(&current.body).is_some()
        && stated_verdict(body).is_none()
    {
        return Err(
            "The report's verdict line would be lost: keep `<!-- feasibility: {...} -->` with a known verdict and effort."
                .to_string(),
        );
    }
    let op = DocWriteOp {
        id: doc_id.to_string(),
        kind: current.kind,
        media_type: DocumentMediaType::Markdown,
        body: with_line_breaks_of(&current.body, body),
        meta: current.meta,
        expected: ExpectedRevision::Exact(revision),
    };
    match store.put(op, user()).await {
        Ok(_) => open_stored(repo, doc_id).await.map(SaveOutcome::Saved),
        Err(DocumentError::Conflict { .. }) => {
            open_stored(repo, doc_id).await.map(SaveOutcome::Conflict)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Saves what the window lists: an idea or a stored document.
pub async fn save_item<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
    title: &str,
    body: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    match doc_id.strip_prefix(IDEA_PREFIX) {
        Some(id) => save_idea(repo, id, title, body, version).await,
        None => save_stored(repo, doc_id, body, version).await,
    }
}

pub async fn comment_idea<D: FoundryDb>(
    repo: &Repo<D>,
    id: &str,
    text: String,
    actor: Actor,
) -> Result<String, String> {
    let text = clean(&text).trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_COMMENT_TEXT {
        return Err(format!(
            "Comment must be 1..={MAX_COMMENT_TEXT} characters."
        ));
    }
    let comment_id = format!("cmt-{}", uuid::Uuid::new_v4().simple());
    let comment = IdeaComment {
        id: comment_id.clone(),
        author: actor.clone(),
        text,
        created_at: repo.now(),
    };
    let mut limit_reached = false;
    match repo
        .update::<IdeaRecord>(id, |idea| {
            if idea.comments.len() >= MAX_COMMENTS_PER_IDEA {
                limit_reached = true;
                return;
            }
            idea.comments.push(comment.clone());
        })
        .await
    {
        Ok(Some(_)) if limit_reached => Err(format!(
            "Idea {id} reached the {MAX_COMMENTS_PER_IDEA}-comment limit."
        )),
        Ok(Some(_)) => {
            let _ = repo
                .audit(
                    actor,
                    "foundry.idea.comment",
                    id,
                    json!({ "comment_id": comment_id }),
                )
                .await;
            Ok(format!("Comment added to {id}."))
        }
        Ok(None) => Err(format!("Idea {id} not found.")),
        Err(err) => Err(format!("Failed to comment on {id}: {err}")),
    }
}

/// `/build` refuses a spec that changed after its review, so its editor is told.
async fn review_warning<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
) -> Result<Option<String>, String> {
    let Some((spec, _)) = doc_id
        .strip_prefix("specs/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return Ok(None);
    };
    let audits: Vec<AuditRecord> = repo.list().await.map_err(text_of)?;
    Ok(audits
        .iter()
        .any(|a| a.action == "plan.ready" && a.subject == spec)
        .then(|| format!("{spec} was already reviewed; after a change it may need /plan again.")))
}

fn idea_version(idea: &IdeaRecord) -> String {
    sha256_hex(format!("{}\0{}", idea.title, idea.text).as_bytes())
}

fn idea_doc(idea: &IdeaRecord) -> ReaderDoc {
    let (title, title_editable) = shown(&idea.title, Editable::TitleAndBody);
    let (body, editable) = shown(&idea.text, title_editable.clone());
    let redaction = RedactContext::from_env();
    ReaderDoc {
        heading: format!("IDEA {} · {:?}", idea.id, idea.status),
        title,
        body,
        comments: idea
            .comments
            .iter()
            .map(|c| {
                let line = format!("{}: {}", c.author.id, c.text);
                redact(&clean(&line), &redaction).into_string()
            })
            .collect(),
        editable: match title_editable {
            Editable::No(_) => title_editable,
            _ => editable,
        },
        no_comments: None,
        save_warning: None,
        version: idea_version(idea),
    }
}

async fn save_idea<D: FoundryDb>(
    repo: &Repo<D>,
    id: &str,
    title: &str,
    body: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    let (title, text) = (clean(title).trim().to_string(), clean(body));
    if title.is_empty() || title.chars().count() > MAX_IDEA_TITLE {
        return Err(format!(
            "An idea's title has 1 to {MAX_IDEA_TITLE} characters."
        ));
    }
    if text.chars().count() > MAX_IDEA_TEXT {
        return Err(format!(
            "An idea's text has at most {MAX_IDEA_TEXT} characters."
        ));
    }
    let _guard = repo.write_guard().await;
    let mut idea = find::<D, IdeaRecord>(repo, id).await?;
    if idea_version(&idea) != version {
        return Ok(SaveOutcome::Conflict(idea_doc(&idea)));
    }
    (idea.title, idea.text) = (title, text);
    repo.put(idea).await.map_err(text_of)?;
    repo.audit(
        user(),
        "foundry.idea.update",
        id,
        json!({ "via": "window" }),
    )
    .await
    .map_err(text_of)?;
    let idea = find::<D, IdeaRecord>(repo, id).await?;
    Ok(SaveOutcome::Saved(idea_doc(&idea)))
}

/// A task made in the dashboard, which has a title and no document.
fn bare_task_doc(task: &TaskRecord) -> ReaderDoc {
    let (title, editable) = shown(&task.title, Editable::Title);
    ReaderDoc {
        heading: format!("TASK {} · {:?}", task.code, task.status),
        title,
        body: "This task has no document, so only its title can be edited.".into(),
        comments: Vec::new(),
        editable,
        no_comments: Some("This task has no document to keep a comment in.".into()),
        save_warning: None,
        version: sha256_hex(task.title.as_bytes()),
    }
}

async fn save_bare_task<D: FoundryDb>(
    repo: &Repo<D>,
    id: &str,
    title: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    let title = clean(title).trim().to_string();
    if title.is_empty() || title.chars().count() > MAX_TASK_TITLE {
        return Err(format!(
            "A task's title has 1 to {MAX_TASK_TITLE} characters."
        ));
    }
    let _guard = repo.write_guard().await;
    let mut task = find::<D, TaskRecord>(repo, id).await?;
    if sha256_hex(task.title.as_bytes()) != version {
        return Ok(SaveOutcome::Conflict(bare_task_doc(&task)));
    }
    task.title = title;
    repo.put(task).await.map_err(text_of)?;
    repo.audit(
        user(),
        "foundry.task.update",
        id,
        json!({ "via": "window" }),
    )
    .await
    .map_err(text_of)?;
    let task = find::<D, TaskRecord>(repo, id).await?;
    Ok(SaveOutcome::Saved(bare_task_doc(&task)))
}

async fn find<D: FoundryDb, R: Record>(repo: &Repo<D>, id: &str) -> Result<R, String> {
    repo.get::<R>(id)
        .await
        .map_err(text_of)?
        .ok_or_else(|| format!("{id} is no longer there."))
}

/// The document of a spec, sprint or task. `None` for a task that has none.
async fn document_id<D: FoundryDb>(
    repo: &Repo<D>,
    target: &TextTarget,
) -> Result<Option<String>, String> {
    Ok(match target {
        TextTarget::Spec(id) => Some(find::<D, SpecRecord>(repo, id).await?.file_path),
        TextTarget::Sprint(id) => Some(find::<D, SprintRecord>(repo, id).await?.file_path),
        TextTarget::Task(id) => find::<D, TaskRecord>(repo, id).await?.file_path,
        TextTarget::Idea(_) => None,
    })
}

/// Opens what the Foundry dashboard shows in its lists.
pub async fn open_text<D: FoundryDb>(
    workspace: &Path,
    repo: &Repo<D>,
    target: &TextTarget,
) -> Result<ReaderDoc, String> {
    if let Some(doc_id) = document_id(repo, target).await? {
        if database_is_in_charge(workspace) {
            return open_stored(repo, &doc_id).await;
        }
        let mut doc = open_file(workspace, &doc_id)?;
        doc.save_warning = review_warning(repo, &doc_id).await?;
        return Ok(doc);
    }
    match target {
        TextTarget::Idea(id) => Ok(idea_doc(&find::<D, IdeaRecord>(repo, id).await?)),
        TextTarget::Task(id) | TextTarget::Spec(id) | TextTarget::Sprint(id) => {
            Ok(bare_task_doc(&find::<D, TaskRecord>(repo, id).await?))
        }
    }
}

pub async fn save_text<D: FoundryDb>(
    workspace: &Path,
    repo: &Repo<D>,
    target: &TextTarget,
    title: &str,
    body: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    if let Some(doc_id) = document_id(repo, target).await? {
        if database_is_in_charge(workspace) {
            return save_stored(repo, &doc_id, body, version).await;
        }
        let warning = review_warning(repo, &doc_id).await?;
        let mut outcome = save_file(workspace, &doc_id, body, version)?;
        let (SaveOutcome::Saved(doc) | SaveOutcome::Conflict(doc)) = &mut outcome;
        doc.save_warning = warning;
        return Ok(outcome);
    }
    match target {
        TextTarget::Idea(id) => save_idea(repo, id, title, body, version).await,
        TextTarget::Task(id) | TextTarget::Spec(id) | TextTarget::Sprint(id) => {
            save_bare_task(repo, id, title, version).await
        }
    }
}

/// Adds a review comment to the document of a spec, sprint or task.
pub async fn comment_text<D: FoundryDb>(
    workspace: &Path,
    repo: &Repo<D>,
    target: &TextTarget,
    comment: &str,
) -> Result<(), String> {
    let Some(doc_id) = document_id(repo, target).await? else {
        return Err("There is no document to keep a comment in.".to_string());
    };
    check_id(&doc_id)?;
    if database_is_in_charge(workspace) {
        return comment_stored(repo, &doc_id, comment, &current_timestamp()).await;
    }
    plan_file(workspace, &doc_id)?;
    save_comment(workspace, &doc_id, comment)
}

/// Opens a document of the workspace, from the store or its folder.
pub fn open_document(workspace: &Path, doc_id: &str) -> Result<ReaderDoc, String> {
    if !database_is_in_charge(workspace) {
        return open_file(workspace, doc_id);
    }
    #[cfg(unix)]
    return super::data::with_store(
        workspace,
        |repo| async move { open_stored(&repo, doc_id).await },
    );
    #[cfg(not(unix))]
    Err("Store mode requires Unix domain sockets.".to_string())
}

pub fn save_document(
    workspace: &Path,
    doc_id: &str,
    title: &str,
    body: &str,
    version: &str,
) -> Result<SaveOutcome, String> {
    if !database_is_in_charge(workspace) {
        return save_file(workspace, doc_id, body, version);
    }
    #[cfg(unix)]
    return super::data::with_store(workspace, |repo| async move {
        save_item(&repo, doc_id, title, body, version).await
    });
    #[cfg(not(unix))]
    Err("Store mode requires Unix domain sockets.".to_string())
}
