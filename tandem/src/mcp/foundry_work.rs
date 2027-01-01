//! Foundry MCP tools for ideas, tasks, queries, activities, and workspace repos CRUD.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::foundry_agents::valid_room;
use super::protocol::{ERR_INTERNAL, ERR_INVALID_PARAMS};
use super::tools::{err_json, ok_json, parse_args};
use crate::factory::redact::RedactContext;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::documents::validate_doc_id;
use crate::foundry::store::models::{
    Actor, AuditRecord, IdeaComment, IdeaRecord, IdeaStatus, MAX_COMMENT_TEXT,
    MAX_COMMENTS_PER_IDEA, MAX_IDEA_TEXT, MAX_IDEA_TITLE, QuestionKind, QuestionRecord,
    QuestionStatus, RepoRecord, TaskRecord, TaskStatus,
};
use crate::foundry::store::repo::Repo;
use crate::planning_view::data::FEASIBILITY_PREFIX;
use crate::prs::repos::{discover, link_codebase_repo};
use crate::sanitize::clean;

const MAX_LIST_LIMIT: usize = 200;

pub fn tool_definitions() -> Vec<Value> {
    let ro = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let wr = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false });
    let ds = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false });
    vec![
        json!({ "name": "foundry_idea_list", "description": "List Foundry ideas.", "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_idea_read", "description": "Read a Foundry idea by id.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_idea_create", "description": "Create a Foundry idea.", "inputSchema": { "type": "object", "properties": { "title": { "type": "string" }, "text": { "type": "string" } }, "required": ["title", "text"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_idea_update", "description": "Update a Foundry idea (title, text, status, verdict, effort, risks, options, sprint, spec, task_ids, feasibility_path).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "title": { "type": "string" }, "text": { "type": "string" }, "status": { "type": "string" }, "verdict": { "type": "string" }, "effort": { "type": "string" }, "risks": { "type": "array", "items": { "type": "string" } }, "options": { "type": "array", "items": { "type": "string" } }, "sprint": { "type": "string" }, "spec": { "type": "string" }, "task_ids": { "type": "array", "items": { "type": "string" } }, "feasibility_path": { "type": "string", "description": "A report under specs/feasibility/." } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_idea_comment", "description": "Append a comment to a Foundry idea (author comes from the authenticated MCP session).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "text": { "type": "string" } }, "required": ["id", "text"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_idea_delete", "description": "Delete a Foundry idea.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_task_list", "description": "List Foundry tasks with optional repo/room/spec/sprint/status filters.", "inputSchema": { "type": "object", "properties": { "repo_id": { "type": "string" }, "room_id": { "type": "string" }, "spec": { "type": "string" }, "sprint": { "type": "string" }, "status": { "type": "string" } }, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_task_create", "description": "Create a Foundry task.", "inputSchema": { "type": "object", "properties": { "title": { "type": "string" }, "code": { "type": "string" }, "spec": { "type": "string" }, "sprint": { "type": "string" }, "repo_id": { "type": "string" }, "room_id": { "type": "string" }, "assignee": { "type": "string" } }, "required": ["title"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_task_update", "description": "Update a Foundry task (title, status, repo_id, room_id, assignee, spec, sprint).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "title": { "type": "string" }, "status": { "type": "string" }, "repo_id": { "type": "string" }, "room_id": { "type": "string" }, "assignee": { "type": "string" }, "spec": { "type": "string" }, "sprint": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_task_delete", "description": "Delete a Foundry task.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_query_list", "description": "List Foundry queries with optional status/repo_id filters.", "inputSchema": { "type": "object", "properties": { "status": { "type": "string" }, "repo_id": { "type": "string" } }, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_query_create", "description": "Create a non-blocking Foundry query for user decision.", "inputSchema": { "type": "object", "properties": { "prompt": { "type": "string" }, "options": { "type": "array", "items": { "type": "string" } }, "task": { "type": "string" }, "sprint": { "type": "string" }, "repo_id": { "type": "string" }, "room_id": { "type": "string" }, "priority": { "type": "string" } }, "required": ["prompt"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_query_answer", "description": "Answer a pending Foundry query (transitions to PROCESSING).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "answer": { "type": "string" } }, "required": ["id", "answer"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_query_progress", "description": "Update PROCESSING progress (0..100) for an answered Foundry query.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "progress_pct": { "type": "integer", "minimum": 0, "maximum": 100 } }, "required": ["id", "progress_pct"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_query_resolve", "description": "Mark a Foundry query ANSWERED/resolved.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_query_delete", "description": "Delete a Foundry query.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_activity_list", "description": "List recent Foundry activity/audit entries.", "inputSchema": { "type": "object", "properties": { "repo_id": { "type": "string" }, "level": { "type": "string" }, "limit": { "type": "integer", "minimum": 1, "maximum": 200 } }, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_activity_append", "description": "Append a Foundry activity log entry.", "inputSchema": { "type": "object", "properties": { "action": { "type": "string" }, "subject": { "type": "string" }, "level": { "type": "string" }, "repo_id": { "type": "string" }, "message": { "type": "string" } }, "required": ["action", "message"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_activity_update", "description": "Update a Foundry activity entry message.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "message": { "type": "string" } }, "required": ["id", "message"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_activity_delete", "description": "Delete a Foundry activity entry.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_activity_clear", "description": "Clear Foundry activity entries.", "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_repo_list", "description": "List repositories registered in Foundry merged with workspace + codebase-symlinks/.", "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_repo_add", "description": "Link a sibling repository into codebase-symlinks/ (validated) and register it in Foundry.", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "name": { "type": "string" }, "stack": { "type": "string" }, "branch": { "type": "string" }, "color": { "type": "string" } }, "required": ["path"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_repo_update", "description": "Update metadata (stack, branch, color, ci_status) for a registered Foundry repo.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "stack": { "type": "string" }, "branch": { "type": "string" }, "color": { "type": "string" }, "ci_status": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_repo_delete", "description": "Remove a repository registration from Foundry (does not delete git files).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ds }),
    ]
}

fn is_report_id(path: &str) -> bool {
    validate_doc_id(path).is_ok() && path.starts_with(FEASIBILITY_PREFIX) && path.ends_with(".md")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdeaCreateArgs {
    title: String,
    text: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdeaUpdateArgs {
    id: String,
    title: Option<String>,
    text: Option<String>,
    status: Option<String>,
    verdict: Option<String>,
    effort: Option<String>,
    risks: Option<Vec<String>>,
    options: Option<Vec<String>>,
    sprint: Option<String>,
    spec: Option<String>,
    task_ids: Option<Vec<String>>,
    feasibility_path: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdeaCommentArgs {
    id: String,
    text: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskListArgs {
    repo_id: Option<String>,
    room_id: Option<String>,
    spec: Option<String>,
    sprint: Option<String>,
    status: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskCreateArgs {
    title: String,
    code: Option<String>,
    spec: Option<String>,
    sprint: Option<String>,
    repo_id: Option<String>,
    room_id: Option<String>,
    assignee: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskUpdateArgs {
    id: String,
    title: Option<String>,
    status: Option<String>,
    repo_id: Option<String>,
    room_id: Option<String>,
    assignee: Option<String>,
    spec: Option<String>,
    sprint: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryListArgs {
    status: Option<String>,
    repo_id: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryCreateArgs {
    prompt: String,
    #[serde(default)]
    options: Vec<String>,
    task: Option<String>,
    sprint: Option<String>,
    repo_id: Option<String>,
    room_id: Option<String>,
    priority: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryAnswerArgs {
    id: String,
    answer: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryProgressArgs {
    id: String,
    progress_pct: u8,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityListArgs {
    repo_id: Option<String>,
    level: Option<String>,
    limit: Option<usize>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityAppendArgs {
    action: String,
    subject: Option<String>,
    level: Option<String>,
    repo_id: Option<String>,
    message: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityUpdateArgs {
    id: String,
    message: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoAddArgs {
    path: String,
    name: Option<String>,
    stack: Option<String>,
    branch: Option<String>,
    color: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoUpdateArgs {
    id: String,
    stack: Option<String>,
    branch: Option<String>,
    color: Option<String>,
    ci_status: Option<String>,
}

fn parse_idea_status(raw: &str) -> Result<IdeaStatus, (i64, String)> {
    serde_json::from_value(json!(raw.to_ascii_uppercase()))
        .map_err(|_| (ERR_INVALID_PARAMS, format!("invalid idea status {raw:?}")))
}

/// Whether a request waits to be merged until the user answers `question`.
async fn holds_a_merge<D: FoundryDb>(
    repo: &Repo<D>,
    question: &QuestionRecord,
) -> Result<bool, (i64, String)> {
    let Some(task) = question.task.as_deref().filter(|_| question.is_open()) else {
        return Ok(false);
    };
    let task = repo.get::<TaskRecord>(task).await.map_err(internal)?;
    Ok(task.is_some_and(|t| t.status == TaskStatus::MergeReady))
}

fn user_only(reason: &str, redaction: &RedactContext) -> Value {
    err_json(json!({ "error": "user_only", "reason": reason }), redaction)
}

const HOLDS_A_MERGE: &str =
    "this question holds a merge; only the user answers it, in the dashboard's Queries";
const MERGE_STATUS: &str =
    "only a delivery run or a merge sets MERGE_READY or MERGED, because auto-merge trusts them";

fn parse_task_status(raw: &str) -> Result<TaskStatus, (i64, String)> {
    serde_json::from_value(json!(raw.to_ascii_uppercase()))
        .map_err(|_| (ERR_INVALID_PARAMS, format!("invalid task status {raw:?}")))
}

fn with_id<R: crate::foundry::store::models::Record>(rec: &R) -> Value {
    let mut val = serde_json::to_value(rec).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("id".to_string(), json!(rec.id()));
    }
    val
}

fn internal(e: impl std::fmt::Display) -> (i64, String) {
    (ERR_INTERNAL, e.to_string())
}

pub async fn call_tool<D: FoundryDb>(
    name: &str,
    raw_args: Value,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
    workspace: Option<&Path>,
) -> Result<Value, (i64, String)> {
    match name {
        "foundry_idea_list" => {
            let _: EmptyArgs = parse_args(raw_args)?;
            let ideas = repo.list::<IdeaRecord>().await.map_err(internal)?;
            Ok(ok_json(
                json!({ "ideas": ideas.iter().map(with_id).collect::<Vec<_>>() }),
                redaction,
            ))
        }
        "foundry_idea_read" => {
            let args: IdArgs = parse_args(raw_args)?;
            match repo.get::<IdeaRecord>(&args.id).await.map_err(internal)? {
                Some(idea) => Ok(ok_json(json!({ "idea": with_id(&idea) }), redaction)),
                None => Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                )),
            }
        }
        "foundry_idea_create" => {
            let args: IdeaCreateArgs = parse_args(raw_args)?;
            let _guard = repo.write_guard().await;
            let ideas = repo.list::<IdeaRecord>().await.map_err(internal)?;
            let next = ideas
                .iter()
                .filter_map(|i| i.id.strip_prefix("idea-")?.parse::<u32>().ok())
                .max()
                .map_or(1, |m| m + 1);
            let title = clean(&args.title).trim().to_string();
            let text = clean(&args.text).trim().to_string();
            if title.is_empty() || title.chars().count() > MAX_IDEA_TITLE {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("idea title must be 1..={MAX_IDEA_TITLE} characters"),
                ));
            }
            if text.chars().count() > MAX_IDEA_TEXT {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("idea text exceeds {MAX_IDEA_TEXT} characters"),
                ));
            }
            let idea = IdeaRecord {
                id: format!("idea-{next}"),
                title,
                text,
                status: IdeaStatus::Inbox,
                feasibility_path: None,
                verdict: None,
                effort: None,
                risks: Vec::new(),
                options: Vec::new(),
                chosen_option: None,
                spec: None,
                sprint: None,
                task_ids: Vec::new(),
                comments: Vec::new(),
                actor: actor.clone(),
                created_at: repo.now(),
            };
            repo.put(idea.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.idea.create",
                    &idea.id,
                    json!({ "title": idea.title }),
                )
                .await;
            Ok(ok_json(json!({ "idea": with_id(&idea) }), redaction))
        }
        "foundry_idea_update" => {
            let args: IdeaUpdateArgs = parse_args(raw_args)?;
            let new_title = match args.title {
                Some(v) => {
                    let title = clean(&v).trim().to_string();
                    if title.is_empty() || title.chars().count() > MAX_IDEA_TITLE {
                        return Err((
                            ERR_INVALID_PARAMS,
                            format!("idea title must be 1..={MAX_IDEA_TITLE} characters"),
                        ));
                    }
                    Some(title)
                }
                None => None,
            };
            let new_text = match args.text {
                Some(v) => {
                    let text = clean(&v).trim().to_string();
                    if text.chars().count() > MAX_IDEA_TEXT {
                        return Err((
                            ERR_INVALID_PARAMS,
                            format!("idea text exceeds {MAX_IDEA_TEXT} characters"),
                        ));
                    }
                    Some(text)
                }
                None => None,
            };
            if let Some(ref path) = args.feasibility_path
                && !is_report_id(path)
            {
                return Err((
                    ERR_INVALID_PARAMS,
                    "feasibility_path must name a .md report under specs/feasibility/".to_string(),
                ));
            }
            let new_status = match args.status {
                Some(v) => Some(parse_idea_status(&v)?),
                None => None,
            };
            let update_res = repo
                .update::<IdeaRecord>(&args.id, |idea| {
                    if let Some(ref v) = new_title {
                        idea.title = v.clone();
                    }
                    if let Some(ref v) = new_text {
                        idea.text = v.clone();
                    }
                    if let Some(v) = new_status {
                        idea.status = v;
                    }
                    if let Some(ref v) = args.verdict {
                        idea.verdict = Some(v.clone());
                    }
                    if let Some(ref v) = args.effort {
                        idea.effort = Some(v.clone());
                    }
                    if let Some(ref v) = args.risks {
                        idea.risks = v.clone();
                    }
                    if let Some(ref v) = args.options {
                        idea.options = v.clone();
                    }
                    if let Some(ref v) = args.sprint {
                        idea.sprint = Some(v.clone());
                    }
                    if let Some(ref v) = args.spec {
                        idea.spec = Some(v.clone());
                    }
                    if let Some(ref v) = args.task_ids {
                        idea.task_ids = v.clone();
                    }
                    if let Some(ref v) = args.feasibility_path {
                        idea.feasibility_path = Some(v.clone());
                    }
                })
                .await
                .map_err(internal)?;
            let Some(idea) = update_res else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            let _ = repo
                .audit(
                    actor,
                    "foundry.idea.update",
                    &idea.id,
                    json!({ "sprint": idea.sprint, "spec": idea.spec }),
                )
                .await;
            Ok(ok_json(json!({ "idea": with_id(&idea) }), redaction))
        }
        "foundry_idea_comment" => {
            let args: IdeaCommentArgs = parse_args(raw_args)?;
            let text = clean(&args.text).trim().to_string();
            if text.is_empty() || text.chars().count() > MAX_COMMENT_TEXT {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("comment text must be 1..={MAX_COMMENT_TEXT} characters"),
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
            let update_res = repo
                .update::<IdeaRecord>(&args.id, |idea| {
                    if idea.comments.len() >= MAX_COMMENTS_PER_IDEA {
                        limit_reached = true;
                        return;
                    }
                    idea.comments.push(comment.clone());
                })
                .await
                .map_err(internal)?;
            let Some(idea) = update_res else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if limit_reached {
                return Ok(err_json(
                    json!({
                        "error": "comment_limit_reached",
                        "id": args.id,
                        "max_comments": MAX_COMMENTS_PER_IDEA,
                    }),
                    redaction,
                ));
            }
            let _ = repo
                .audit(
                    actor,
                    "foundry.idea.comment",
                    &idea.id,
                    json!({ "comment_id": comment_id }),
                )
                .await;
            Ok(ok_json(
                json!({ "idea": with_id(&idea), "comment_id": comment_id }),
                redaction,
            ))
        }
        "foundry_idea_delete" => {
            let args: IdArgs = parse_args(raw_args)?;
            repo.delete::<IdeaRecord>(&args.id)
                .await
                .map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.idea.delete", &args.id, json!({}))
                .await;
            Ok(ok_json(json!({ "deleted": args.id }), redaction))
        }
        "foundry_task_list" => {
            let args: TaskListArgs = parse_args(raw_args)?;
            let mut tasks = repo.list::<TaskRecord>().await.map_err(internal)?;
            if let Some(r) = args.repo_id {
                tasks.retain(|t| t.repo_id.as_deref() == Some(r.as_str()));
            }
            if let Some(r) = args.room_id {
                tasks.retain(|t| {
                    t.room_id
                        .as_deref()
                        .is_some_and(|x| x.eq_ignore_ascii_case(&r))
                });
            }
            if let Some(s) = args.spec {
                tasks.retain(|t| t.spec.as_deref() == Some(s.as_str()));
            }
            if let Some(s) = args.sprint {
                tasks.retain(|t| t.sprint.as_deref() == Some(s.as_str()));
            }
            if let Some(st) = args.status {
                let parsed = parse_task_status(&st)?;
                tasks.retain(|t| t.status == parsed);
            }
            Ok(ok_json(
                json!({ "tasks": tasks.iter().map(with_id).collect::<Vec<_>>() }),
                redaction,
            ))
        }
        "foundry_task_create" => {
            let args: TaskCreateArgs = parse_args(raw_args)?;
            if let Some(ref rm) = args.room_id
                && !valid_room(&rm.to_ascii_uppercase())
            {
                return Err((ERR_INVALID_PARAMS, format!("invalid room_id {rm:?}")));
            }
            let tasks = repo.list::<TaskRecord>().await.map_err(internal)?;
            let next = tasks
                .iter()
                .filter_map(|t| t.id.strip_prefix("task-")?.parse::<u32>().ok())
                .max()
                .map_or(1, |m| m + 1);
            let code = args.code.unwrap_or_else(|| format!("TASK-{next:03}"));
            let id = format!("task-{next}");
            let task = TaskRecord {
                id: id.clone(),
                spec: args.spec,
                sprint: args.sprint,
                code,
                title: args.title,
                file_path: None,
                content_hash: None,
                owned_paths: Vec::new(),
                depends_on: Vec::new(),
                verify_cmd: None,
                status: TaskStatus::Queued,
                objectives_done: 0,
                objectives_total: 0,
                progress_pct: 0.0,
                worktree_path: None,
                branch_name: None,
                retry_count: 0,
                review_rounds: 0,
                repo_id: args.repo_id,
                room_id: match args.room_id {
                    Some(r) => {
                        let up = r.to_ascii_uppercase();
                        if !crate::foundry::store::models::FOUNDRY_ROOMS.contains(&up.as_str()) {
                            return Err((ERR_INVALID_PARAMS, format!("invalid room {r:?}")));
                        }
                        Some(up)
                    }
                    None => None,
                },
                assignee: args.assignee,
            };
            repo.put(task.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.task.create",
                    &id,
                    json!({ "code": task.code, "room_id": task.room_id }),
                )
                .await;
            Ok(ok_json(json!({ "task": with_id(&task) }), redaction))
        }
        "foundry_task_update" => {
            let args: TaskUpdateArgs = parse_args(raw_args)?;
            let Some(mut task) = repo.get::<TaskRecord>(&args.id).await.map_err(internal)? else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if let Some(v) = args.title {
                task.title = v;
            }
            if let Some(v) = args.status {
                let status = parse_task_status(&v)?;
                if matches!(status, TaskStatus::MergeReady | TaskStatus::Merged)
                    && status != task.status
                {
                    return Ok(user_only(MERGE_STATUS, redaction));
                }
                task.status = status;
            }
            if let Some(v) = args.repo_id {
                task.repo_id = Some(v);
            }
            if let Some(v) = args.room_id {
                let upper = v.to_ascii_uppercase();
                if !valid_room(&upper) {
                    return Err((ERR_INVALID_PARAMS, format!("invalid room_id {v:?}")));
                }
                task.room_id = Some(upper);
            }
            if let Some(v) = args.assignee {
                task.assignee = Some(v);
            }
            if let Some(v) = args.spec {
                task.spec = Some(v);
            }
            if let Some(v) = args.sprint {
                task.sprint = Some(v);
            }
            repo.put(task.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.task.update",
                    &task.id,
                    json!({ "status": task.status, "room_id": task.room_id }),
                )
                .await;
            Ok(ok_json(json!({ "task": with_id(&task) }), redaction))
        }
        "foundry_task_delete" => {
            let args: IdArgs = parse_args(raw_args)?;
            repo.delete::<TaskRecord>(&args.id)
                .await
                .map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.task.delete", &args.id, json!({}))
                .await;
            Ok(ok_json(json!({ "deleted": args.id }), redaction))
        }
        "foundry_query_list" => {
            let args: QueryListArgs = parse_args(raw_args)?;
            let mut queries = repo.list::<QuestionRecord>().await.map_err(internal)?;
            if let Some(st) = args.status {
                let upper = st.to_ascii_uppercase();
                queries.retain(|q| {
                    serde_json::to_value(q.status)
                        .ok()
                        .and_then(|v| v.as_str().map(|s| s == upper))
                        .unwrap_or(false)
                });
            }
            if let Some(r) = args.repo_id {
                queries.retain(|q| q.repo_id.as_deref() == Some(r.as_str()));
            }
            Ok(ok_json(
                json!({ "queries": queries.iter().map(with_id).collect::<Vec<_>>() }),
                redaction,
            ))
        }
        "foundry_query_create" => {
            let args: QueryCreateArgs = parse_args(raw_args)?;
            let existing = repo.list::<QuestionRecord>().await.map_err(internal)?;
            let next = existing
                .iter()
                .filter_map(|q| q.id.strip_prefix("QRY-")?.parse::<u32>().ok())
                .max()
                .map_or(1, |m| m + 1);
            let id = format!("QRY-{next:02}");
            let q = QuestionRecord {
                id: id.clone(),
                sprint: args.sprint,
                task: args.task,
                kind: QuestionKind::Decision,
                prompt: args.prompt,
                options: args.options,
                answer: None,
                kb_checked_paths: Vec::new(),
                kb_vagueness_reason: None,
                status: QuestionStatus::Pending,
                actor: actor.clone(),
                severity: None,
                progress_pct: 0,
                resolved_at: None,
                repo_id: args.repo_id,
                room_id: match args.room_id {
                    Some(r) => {
                        let up = r.to_ascii_uppercase();
                        if !crate::foundry::store::models::FOUNDRY_ROOMS.contains(&up.as_str()) {
                            return Err((ERR_INVALID_PARAMS, format!("invalid room {r:?}")));
                        }
                        Some(up)
                    }
                    None => None,
                },
                priority: args.priority.or_else(|| Some("P1".to_string())),
            };
            repo.put(q.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.query.create",
                    &id,
                    json!({ "repo_id": q.repo_id, "room_id": q.room_id }),
                )
                .await;
            Ok(ok_json(json!({ "query": with_id(&q) }), redaction))
        }
        "foundry_query_answer" => {
            let args: QueryAnswerArgs = parse_args(raw_args)?;
            let Some(mut q) = repo
                .get::<QuestionRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            q.answer = Some(args.answer);
            q.status = QuestionStatus::Processing;
            q.progress_pct = 10;
            repo.put(q.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.query.answer", &q.id, json!({}))
                .await;
            Ok(ok_json(json!({ "query": with_id(&q) }), redaction))
        }
        "foundry_query_progress" => {
            let args: QueryProgressArgs = parse_args(raw_args)?;
            if args.progress_pct > 100 {
                return Err((
                    ERR_INVALID_PARAMS,
                    "progress_pct must be 0..=100".to_string(),
                ));
            }
            let Some(mut q) = repo
                .get::<QuestionRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if args.progress_pct >= 100 && holds_a_merge(repo, &q).await? {
                return Ok(user_only(HOLDS_A_MERGE, redaction));
            }
            q.progress_pct = args.progress_pct;
            if args.progress_pct >= 100 {
                q.status = QuestionStatus::Answered;
                q.resolved_at = Some(repo.now());
            } else {
                q.status = QuestionStatus::Processing;
            }
            repo.put(q.clone()).await.map_err(internal)?;
            Ok(ok_json(json!({ "query": with_id(&q) }), redaction))
        }
        "foundry_query_resolve" => {
            let args: IdArgs = parse_args(raw_args)?;
            let Some(mut q) = repo
                .get::<QuestionRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if holds_a_merge(repo, &q).await? {
                return Ok(user_only(HOLDS_A_MERGE, redaction));
            }
            q.status = QuestionStatus::Answered;
            q.progress_pct = 100;
            q.resolved_at = Some(repo.now());
            repo.put(q.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.query.resolve", &q.id, json!({}))
                .await;
            Ok(ok_json(json!({ "query": with_id(&q) }), redaction))
        }
        "foundry_query_delete" => {
            let args: IdArgs = parse_args(raw_args)?;
            let question = repo
                .get::<QuestionRecord>(&args.id)
                .await
                .map_err(internal)?;
            if let Some(question) = question
                && holds_a_merge(repo, &question).await?
            {
                return Ok(user_only(HOLDS_A_MERGE, redaction));
            }
            repo.delete::<QuestionRecord>(&args.id)
                .await
                .map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.query.delete", &args.id, json!({}))
                .await;
            Ok(ok_json(json!({ "deleted": args.id }), redaction))
        }
        "foundry_activity_list" => {
            let args: ActivityListArgs = parse_args(raw_args)?;
            let mut rows = repo.list::<AuditRecord>().await.map_err(internal)?;
            if let Some(ref r) = args.repo_id {
                rows.retain(|a| {
                    a.details.get("repo_id").and_then(Value::as_str) == Some(r.as_str())
                });
            }
            if let Some(ref lv) = args.level {
                let up = lv.to_ascii_uppercase();
                rows.retain(|a| {
                    a.details
                        .get("level")
                        .and_then(Value::as_str)
                        .is_some_and(|x| x.eq_ignore_ascii_case(&up))
                });
            }
            rows.sort_by(|a, b| b.at.total_cmp(&a.at));
            rows.truncate(args.limit.unwrap_or(50).clamp(1, MAX_LIST_LIMIT));
            Ok(ok_json(
                json!({ "activities": rows.iter().map(with_id).collect::<Vec<_>>() }),
                redaction,
            ))
        }
        "foundry_activity_append" => {
            let args: ActivityAppendArgs = parse_args(raw_args)?;
            let existing = repo.list::<AuditRecord>().await.map_err(internal)?;
            let next = existing
                .iter()
                .filter_map(|a| a.id.strip_prefix("act-")?.parse::<u32>().ok())
                .max()
                .map_or(1, |m| m + 1);
            let id = format!("act-{next}");
            let record = AuditRecord {
                id: id.clone(),
                at: repo.now(),
                actor,
                action: args.action,
                subject: args.subject.unwrap_or_else(|| "x-repo".to_string()),
                details: json!({
                    "level": args.level.unwrap_or_else(|| "INFO".to_string()).to_ascii_uppercase(),
                    "repo_id": args.repo_id.unwrap_or_else(|| "x-repo".to_string()),
                    "message": args.message
                }),
            };
            repo.put(record.clone()).await.map_err(internal)?;
            Ok(ok_json(json!({ "activity": with_id(&record) }), redaction))
        }
        "foundry_activity_update" => {
            let args: ActivityUpdateArgs = parse_args(raw_args)?;
            if !args.id.starts_with("act-") {
                return Ok(err_json(
                    json!({ "error": "protected_record", "id": args.id }),
                    redaction,
                ));
            }
            let Some(mut row) = repo.get::<AuditRecord>(&args.id).await.map_err(internal)? else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if let Some(obj) = row.details.as_object_mut() {
                obj.insert("message".to_string(), json!(args.message));
            } else {
                row.details = json!({ "message": args.message });
            }
            repo.put(row.clone()).await.map_err(internal)?;
            Ok(ok_json(json!({ "activity": with_id(&row) }), redaction))
        }
        "foundry_activity_delete" => {
            let args: IdArgs = parse_args(raw_args)?;
            if !args.id.starts_with("act-") {
                return Ok(err_json(
                    json!({ "error": "protected_record", "id": args.id }),
                    redaction,
                ));
            }
            repo.delete::<AuditRecord>(&args.id)
                .await
                .map_err(internal)?;
            Ok(ok_json(json!({ "deleted": args.id }), redaction))
        }
        "foundry_activity_clear" => {
            let _: EmptyArgs = parse_args(raw_args)?;
            let rows = repo.list::<AuditRecord>().await.map_err(internal)?;
            let mut cleared = 0usize;
            for row in rows {
                if row.id.starts_with("act-") {
                    repo.delete::<AuditRecord>(&row.id)
                        .await
                        .map_err(internal)?;
                    cleared += 1;
                }
            }
            Ok(ok_json(json!({ "cleared": cleared }), redaction))
        }
        "foundry_repo_list" => {
            let _: EmptyArgs = parse_args(raw_args)?;
            let mut stored = repo.list::<RepoRecord>().await.map_err(internal)?;
            if let Some(ws) = workspace {
                for disc in discover(ws) {
                    if !stored.iter().any(|r| r.id == disc.name) {
                        let branch = crate::prs::repos::detect_git_branch(&disc.path);
                        stored.push(RepoRecord {
                            id: disc.name.clone(),
                            name: disc.name,
                            path: disc.path.to_string_lossy().into_owned(),
                            stack: "Unknown".to_string(),
                            branch,
                            color: "#33e6ff".to_string(),
                            ci_status: "UNKNOWN".to_string(),
                            is_symlink: disc.path != ws,
                        });
                    }
                }
            }
            stored.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(ok_json(
                json!({ "repos": stored.iter().map(with_id).collect::<Vec<_>>() }),
                redaction,
            ))
        }
        "foundry_repo_add" => {
            let args: RepoAddArgs = parse_args(raw_args)?;
            let ws = workspace.ok_or((ERR_INTERNAL, "workspace path not known".to_string()))?;
            let (name, canon) = link_codebase_repo(ws, Path::new(&args.path), args.name.as_deref())
                .map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let rec = RepoRecord {
                id: name.clone(),
                name: name.clone(),
                path: canon.to_string_lossy().into_owned(),
                stack: args.stack.unwrap_or_else(|| "Unknown".to_string()),
                branch: args.branch.unwrap_or_else(|| "main".to_string()),
                color: args.color.unwrap_or_else(|| "#33e6ff".to_string()),
                ci_status: "UNKNOWN".to_string(),
                is_symlink: true,
            };
            repo.put(rec.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.repo.add",
                    &name,
                    json!({ "path": rec.path }),
                )
                .await;
            Ok(ok_json(json!({ "repo": with_id(&rec) }), redaction))
        }
        "foundry_repo_update" => {
            let args: RepoUpdateArgs = parse_args(raw_args)?;
            let Some(mut rec) = repo.get::<RepoRecord>(&args.id).await.map_err(internal)? else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if let Some(v) = args.stack {
                rec.stack = v;
            }
            if let Some(v) = args.branch {
                rec.branch = v;
            }
            if let Some(v) = args.color {
                rec.color = v;
            }
            if let Some(v) = args.ci_status {
                rec.ci_status = v.to_ascii_uppercase();
            }
            repo.put(rec.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.repo.update",
                    &rec.id,
                    json!({ "ci_status": rec.ci_status }),
                )
                .await;
            Ok(ok_json(json!({ "repo": with_id(&rec) }), redaction))
        }
        "foundry_repo_delete" => {
            let args: IdArgs = parse_args(raw_args)?;
            repo.delete::<RepoRecord>(&args.id)
                .await
                .map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.repo.delete", &args.id, json!({}))
                .await;
            Ok(ok_json(json!({ "deleted": args.id }), redaction))
        }
        other => Err((
            ERR_INVALID_PARAMS,
            format!("unknown foundry work tool: {other}"),
        )),
    }
}
