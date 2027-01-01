//! Data loading and review comment persistence for the planning window.

use std::path::Path;
use std::sync::Arc;

use super::texts::comment_idea;
use crate::factory::redact::{RedactContext, redact};
use crate::factory::store::write_atomic;
use crate::foundry::store::FoundryDb;
#[cfg(unix)]
use crate::foundry::store::client::RemoteDb;
use crate::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use crate::foundry::store::models::{Actor, ActorKind, DocumentMediaType, IdeaRecord};
use crate::foundry::store::repo::Repo;
use crate::planning::specs::{list_phases, parse_phase};
use crate::planning::sprints::list_sprints;
use crate::planning::{Documents, FolderDocuments, StoreDocuments, group_by_dir};
use crate::sanitize::clean;
use crate::sources::planning::database_is_in_charge;

pub const REVIEW_COMMENTS_HEADING: &str = "## Review Comments";
pub const MAX_COMMENT_CHARS: usize = 1000;
pub const FEASIBILITY_PREFIX: &str = "specs/feasibility/";
pub const IDEA_PREFIX: &str = "ideas/";
const VERDICTS: [&str; 4] = [
    "feasible",
    "feasible-with-caveats",
    "needs-spike",
    "not-feasible",
];
const EFFORTS: [&str; 4] = ["S", "M", "L", "XL"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanningTab {
    Sprints,
    Specs,
    Tasks,
    Ideas,
    Feasibility,
}

impl PlanningTab {
    pub const ALL: [Self; 5] = [
        Self::Sprints,
        Self::Specs,
        Self::Tasks,
        Self::Ideas,
        Self::Feasibility,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sprints => "Sprints",
            Self::Specs => "Specs",
            Self::Tasks => "Tasks",
            Self::Ideas => "Ideas",
            Self::Feasibility => "Feasibility",
        }
    }

    /// Whether folder mode has nothing to show in this tab.
    pub const fn needs_store(self) -> bool {
        matches!(self, Self::Ideas | Self::Feasibility)
    }

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[(self as usize + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanningItem {
    pub tab: PlanningTab,
    pub id: String,
    pub title: String,
    pub status: String,
    pub subtitle: String,
    pub doc_id: String,
    pub body: String,
    pub comments: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanningSnapshot {
    pub sprints: Vec<PlanningItem>,
    pub specs: Vec<PlanningItem>,
    pub tasks: Vec<PlanningItem>,
    pub ideas: Vec<PlanningItem>,
    pub feasibility: Vec<PlanningItem>,
    pub store_mode: bool,
}

impl PlanningSnapshot {
    pub fn items(&self, tab: PlanningTab) -> &[PlanningItem] {
        match tab {
            PlanningTab::Sprints => &self.sprints,
            PlanningTab::Specs => &self.specs,
            PlanningTab::Tasks => &self.tasks,
            PlanningTab::Ideas => &self.ideas,
            PlanningTab::Feasibility => &self.feasibility,
        }
    }
}

pub fn valid_planning_doc_id(doc_id: &str) -> bool {
    if doc_id.is_empty()
        || doc_id.starts_with('/')
        || doc_id.contains('\\')
        || doc_id.contains("..")
        || doc_id.chars().any(char::is_control)
    {
        return false;
    }
    doc_id.starts_with("specs/") || doc_id.starts_with("sprints/")
}

pub fn parse_review_comments(body: &str) -> Vec<String> {
    let mut in_section = false;
    let mut comments = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case(REVIEW_COMMENTS_HEADING) {
            in_section = true;
            continue;
        }
        if in_section && trimmed.starts_with("## ") {
            break;
        }
        if in_section && let Some(item) = trimmed.strip_prefix("- ") {
            let ctx = RedactContext::from_env();
            comments.push(redact(&clean(item), &ctx).to_string());
        }
    }
    comments
}

pub fn append_review_comment(body: &str, comment: &str, timestamp: &str) -> Result<String, String> {
    let cleaned = comment
        .replace(['\r', '\n'], " ")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return Err("Comment cannot be empty.".to_string());
    }
    if cleaned.chars().count() > MAX_COMMENT_CHARS {
        return Err(format!(
            "Comment must be {MAX_COMMENT_CHARS} characters or fewer."
        ));
    }
    let entry = format!("- [{timestamp}] (user, open): {cleaned}");
    let lines: Vec<&str> = body.split('\n').collect();
    if let Some(sec_idx) = lines
        .iter()
        .position(|l| l.trim().eq_ignore_ascii_case(REVIEW_COMMENTS_HEADING))
    {
        let end = lines[sec_idx + 1..]
            .iter()
            .position(|l| l.trim().starts_with("## "))
            .map_or(lines.len(), |off| sec_idx + 1 + off);
        let mut insert_at = end;
        while insert_at > sec_idx + 1 && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        let mut out: Vec<String> = lines[..insert_at]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        if insert_at == sec_idx + 1 {
            out.push(String::new());
        }
        out.push(entry);
        if insert_at < lines.len() {
            out.push(String::new());
            out.extend(lines[insert_at..].iter().map(|s| (*s).to_string()));
        }
        let mut joined = out.join("\n");
        if !joined.ends_with('\n') {
            joined.push('\n');
        }
        return Ok(joined);
    }
    let base = body.trim_end_matches('\n');
    if base.is_empty() {
        Ok(format!("{REVIEW_COMMENTS_HEADING}\n\n{entry}\n"))
    } else {
        Ok(format!("{base}\n\n{REVIEW_COMMENTS_HEADING}\n\n{entry}\n"))
    }
}

pub async fn load_from_docs<D: Documents>(
    docs: &D,
    store_mode: bool,
) -> Result<PlanningSnapshot, String> {
    let mut snap = PlanningSnapshot {
        store_mode,
        ..PlanningSnapshot::default()
    };

    if let Ok(sprint_summaries) = list_sprints(docs).await {
        for summary in sprint_summaries {
            let doc_id = format!("sprints/{}/sprint.md", summary.sprint);
            let body = docs.get(&doc_id).await.ok().flatten().unwrap_or_default();
            let comments = parse_review_comments(&body);
            snap.sprints.push(PlanningItem {
                tab: PlanningTab::Sprints,
                id: summary.sprint.clone(),
                title: if summary.title.trim().is_empty() {
                    summary.sprint.clone()
                } else {
                    summary.title.clone()
                },
                status: if summary.status.trim().is_empty() {
                    "unknown".into()
                } else {
                    summary.status.clone()
                },
                subtitle: format!("{} · {} phase(s)", summary.sprint, summary.phases.len()),
                doc_id,
                body,
                comments,
            });
        }
    }

    if let Ok(phases) = list_phases(docs).await {
        for summary in phases {
            let entries = docs
                .list_prefix(&format!("specs/{}/", summary.dir))
                .await
                .unwrap_or_default();
            let files = group_by_dir(entries, "specs")
                .remove(&summary.dir)
                .unwrap_or_default();
            let parsed = parse_phase(&summary.dir, &files);
            let impl_doc_id = format!("specs/{}/impl.md", summary.dir);
            let impl_body = files.get("impl.md").cloned().unwrap_or_default();
            let done = parsed.counts.get("Done").copied().unwrap_or(0);
            let total = parsed.tasks.len();
            let spec_status = if total > 0 && done == total {
                "Done"
            } else if parsed.counts.get("In Progress").copied().unwrap_or(0) > 0 {
                "In Progress"
            } else if parsed.counts.get("Blocked").copied().unwrap_or(0) > 0 {
                "Blocked"
            } else {
                "Pending"
            };
            snap.specs.push(PlanningItem {
                tab: PlanningTab::Specs,
                id: summary.dir.clone(),
                title: parsed.title.unwrap_or_else(|| summary.dir.clone()),
                status: spec_status.to_string(),
                subtitle: format!("{} · {done}/{total} done", summary.dir),
                doc_id: impl_doc_id,
                comments: parse_review_comments(&impl_body),
                body: impl_body,
            });

            for task in parsed.tasks {
                let task_doc_id = task
                    .file
                    .clone()
                    .unwrap_or_else(|| format!("specs/{}/{}.md", summary.dir, task.id));
                let file_name = task_doc_id.rsplit('/').next().unwrap_or(&task_doc_id);
                let task_body = files.get(file_name).cloned().unwrap_or_default();
                snap.tasks.push(PlanningItem {
                    tab: PlanningTab::Tasks,
                    id: format!("{}/{}", summary.dir, task.id),
                    title: task.title.unwrap_or_else(|| task.id.clone()),
                    status: task.status,
                    subtitle: format!("{} · {}", summary.dir, task.id),
                    doc_id: task_doc_id,
                    comments: parse_review_comments(&task_body),
                    body: task_body,
                });
            }
        }
    }

    Ok(snap)
}

fn safe_line(text: &str, context: &RedactContext) -> String {
    redact(&clean(text), context).into_string()
}

pub(super) fn report_item(doc_id: String, body: String) -> PlanningItem {
    let name = doc_id
        .trim_start_matches(FEASIBILITY_PREFIX)
        .trim_end_matches(".md")
        .to_string();
    let title = body
        .lines()
        .find_map(|line| line.strip_prefix("# "))
        .map_or_else(
            || name.clone(),
            |line| safe_line(line.trim(), &RedactContext::from_env()),
        );
    PlanningItem {
        tab: PlanningTab::Feasibility,
        id: name.clone(),
        title,
        status: stated_verdict(&body).unwrap_or_else(|| "no verdict".into()),
        subtitle: name,
        comments: parse_review_comments(&body),
        doc_id,
        body,
    }
}

/// The verdict on a report's machine-readable line, as `idea.py` reads it.
pub(super) fn stated_verdict(body: &str) -> Option<String> {
    let json = body.lines().find_map(|line| {
        line.strip_prefix("<!-- feasibility: ")?
            .strip_suffix(" -->")
    })?;
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let one_of = |key: &str, allowed: &[&str]| {
        let stated = value.get(key)?.as_str()?;
        allowed.contains(&stated).then(|| stated.to_string())
    };
    one_of("effort", &EFFORTS)?;
    one_of("verdict", &VERDICTS)
}

pub(super) fn idea_item(idea: IdeaRecord, context: &RedactContext) -> PlanningItem {
    let status = serde_json::to_value(idea.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into());
    PlanningItem {
        tab: PlanningTab::Ideas,
        title: safe_line(&idea.title, context),
        status,
        subtitle: idea.id.clone(),
        doc_id: format!("{IDEA_PREFIX}{}", idea.id),
        comments: idea
            .comments
            .iter()
            .map(|c| safe_line(&format!("{}: {}", c.author.id, c.text), context))
            .collect(),
        body: idea.text,
        id: idea.id,
    }
}

/// Everything the window lists in store mode.
pub async fn load_stored<D: FoundryDb>(repo: &Repo<D>) -> Result<PlanningSnapshot, String> {
    let actor = Actor {
        kind: ActorKind::User,
        id: "planning-view".into(),
    };
    let docs = StoreDocuments::new(DocumentStore::new(repo.clone()), actor);
    let mut snap = load_from_docs(&docs, true).await?;

    let mut ideas: Vec<IdeaRecord> = repo.list().await.map_err(|e| e.to_string())?;
    ideas.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
    let context = RedactContext::from_env();
    snap.ideas = ideas
        .into_iter()
        .map(|idea| idea_item(idea, &context))
        .collect();

    let mut reports = docs
        .list_prefix(FEASIBILITY_PREFIX)
        .await
        .map_err(|e| e.to_string())?;
    reports.retain(|(id, _)| id.ends_with(".md"));
    reports.sort();
    snap.feasibility = reports
        .into_iter()
        .map(|(id, body)| report_item(id, body))
        .collect();
    Ok(snap)
}

pub(super) fn current_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

pub fn load_workspace(workspace: &Path) -> Result<PlanningSnapshot, String> {
    if database_is_in_charge(workspace) {
        #[cfg(unix)]
        {
            return load_workspace_store(workspace);
        }
        #[cfg(not(unix))]
        {
            return Err("Store mode requires Unix domain sockets.".to_string());
        }
    }
    let docs = FolderDocuments::new(workspace);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(load_from_docs(&docs, false))
}

pub fn save_comment(workspace: &Path, doc_id: &str, comment: &str) -> Result<(), String> {
    let stored_idea = doc_id.starts_with(IDEA_PREFIX) && database_is_in_charge(workspace);
    if !stored_idea && !valid_planning_doc_id(doc_id) {
        return Err(format!(
            "Refusing to comment on invalid document path: {doc_id}"
        ));
    }
    let ts = current_timestamp();
    if database_is_in_charge(workspace) {
        #[cfg(unix)]
        {
            return with_store(workspace, |repo| async move {
                comment_stored(&repo, doc_id, comment, &ts).await
            });
        }
        #[cfg(not(unix))]
        {
            return Err("Store mode requires Unix domain sockets.".to_string());
        }
    }
    let target = workspace.join(doc_id);
    let meta =
        std::fs::symlink_metadata(&target).map_err(|e| format!("Cannot read {doc_id}: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("Refusing to edit non-regular file: {doc_id}"));
    }
    let existing = std::fs::read_to_string(&target).map_err(|e| e.to_string())?;
    let updated = append_review_comment(&existing, comment, &ts)?;
    write_atomic(&target, updated.as_bytes()).map_err(|e| e.to_string())?;
    Ok(())
}

/// Runs `work` on the workspace store, starting its service when needed.
#[cfg(unix)]
pub(super) fn with_store<T, F>(
    workspace: &Path,
    work: impl FnOnce(Repo<RemoteDb>) -> F,
) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    use crate::foundry::store::service::ensure_service_running_with;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let client = ensure_service_running_with(
            workspace,
            env!("CARGO_PKG_VERSION"),
            crate::store_cmd::spawn_service,
        )
        .await
        .map_err(|e| e.to_string())?;
        work(Repo::new(Arc::new(RemoteDb::from_client(client)))).await
    })
}

#[cfg(unix)]
fn load_workspace_store(workspace: &Path) -> Result<PlanningSnapshot, String> {
    with_store(workspace, |repo| async move { load_stored(&repo).await })
}

pub(super) fn user() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: std::env::var("USER").unwrap_or_else(|_| "user".into()),
    }
}

/// Adds a review comment to the current revision of a stored document.
pub async fn comment_stored<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
    comment: &str,
    timestamp: &str,
) -> Result<(), String> {
    if let Some(id) = doc_id.strip_prefix(IDEA_PREFIX) {
        return comment_idea(repo, id, comment.to_string(), user())
            .await
            .map(|_| ());
    }
    let store = DocumentStore::new(repo.clone());
    let doc = store
        .get(doc_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Document not found: {doc_id}"))?;
    let updated = append_review_comment(&doc.body, comment, timestamp)?;
    let op = DocWriteOp {
        id: doc_id.to_string(),
        kind: doc.kind,
        media_type: DocumentMediaType::Markdown,
        body: updated,
        meta: doc.meta,
        expected: ExpectedRevision::Exact(doc.revision),
    };
    store.put(op, user()).await.map_err(|e| e.to_string())?;
    Ok(())
}
