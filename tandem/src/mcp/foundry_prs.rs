//! Foundry MCP tools for pull requests, coordinated merge sets, and bounded redacted diffs.

use serde::Deserialize;
use serde_json::{Value, json};

use super::foundry_agents::valid_room;
use super::protocol::{ERR_INTERNAL, ERR_INVALID_PARAMS};
use super::tools::{MAX_TOOL_OUTPUT_CHARS, err_json, ok_json, parse_args};
use crate::factory::redact::RedactContext;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{Actor, PrState, PullRequestRecord, TaskRecord, TaskStatus};
use crate::foundry::store::repo::Repo;

pub fn tool_definitions() -> Vec<Value> {
    let ro = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let wr = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false });
    let ds = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false });
    vec![
        json!({ "name": "foundry_pr_list", "description": "List Foundry pull requests with optional repo_id, state, or merge_set filter.", "inputSchema": { "type": "object", "properties": { "repo_id": { "type": "string" }, "state": { "type": "string" }, "merge_set": { "type": "string" } }, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_pr_read", "description": "Read a Foundry pull request record.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_pr_diff", "description": "Return a bounded, secret-redacted unified diff for a Foundry PR.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "max_chars": { "type": "integer", "minimum": 1, "maximum": 65536 } }, "required": ["id"], "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_pr_update", "description": "Update Foundry PR metadata (title, merge_set, merge_order, room_id, ci_status, review_status, diff_preview).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "title": { "type": "string" }, "merge_set": { "type": "string" }, "merge_order": { "type": "integer", "minimum": 1 }, "room_id": { "type": "string" }, "ci_status": { "type": "string" }, "review_status": { "type": "string" }, "diff_preview": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_pr_approve", "description": "Mark a Foundry PR APPROVED after review.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_pr_merge", "description": "Merge a Foundry PR verifying expected head_sha, CI:PASS, and APPROVED (or explicit force + ack reason).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "expected_head_sha": { "type": "string" }, "force": { "type": "boolean" }, "ack": { "type": "string" } }, "required": ["id", "expected_head_sha"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_pr_merge_set", "description": "Coordinated merge of an ordered multi-repo PR set. Refuses unless every OPEN PR in the set is CI:PASS and APPROVED.", "inputSchema": { "type": "object", "properties": { "merge_set": { "type": "string" } }, "required": ["merge_set"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_pr_delete", "description": "Delete a Foundry PR record.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ds }),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    repo_id: Option<String>,
    state: Option<String>,
    merge_set: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffArgs {
    id: String,
    max_chars: Option<usize>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    id: String,
    title: Option<String>,
    merge_set: Option<String>,
    merge_order: Option<u32>,
    room_id: Option<String>,
    ci_status: Option<String>,
    review_status: Option<String>,
    diff_preview: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeArgs {
    id: String,
    expected_head_sha: String,
    #[serde(default)]
    force: bool,
    ack: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeSetArgs {
    merge_set: String,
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

fn is_ci_pass(status: &str) -> bool {
    matches!(
        status.to_ascii_uppercase().as_str(),
        "PASS" | "PASSED" | "SUCCESS"
    )
}

fn is_approved(status: &str) -> bool {
    status.eq_ignore_ascii_case("APPROVED")
}

async fn mark_merged<D: FoundryDb>(
    repo: &Repo<D>,
    pr: &mut PullRequestRecord,
    actor: Actor,
    action: &str,
    details: Value,
) -> Result<(), (i64, String)> {
    pr.state = PrState::Merged;
    pr.review_status = "APPROVED".to_string();
    pr.ci_status = "PASS".to_string();
    repo.put(pr.clone()).await.map_err(internal)?;
    if let Some(ref tid) = pr.task
        && let Some(mut task) = repo.get::<TaskRecord>(tid).await.map_err(internal)?
    {
        task.status = TaskStatus::Merged;
        repo.put(task).await.map_err(internal)?;
    }
    let _ = repo.audit(actor, action, &pr.id, details).await;
    Ok(())
}

pub async fn call_tool<D: FoundryDb>(
    name: &str,
    raw_args: Value,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
) -> Result<Value, (i64, String)> {
    match name {
        "foundry_pr_list" => {
            let args: ListArgs = parse_args(raw_args)?;
            let mut prs = repo.list::<PullRequestRecord>().await.map_err(internal)?;
            if let Some(r) = args.repo_id {
                prs.retain(|p| p.repo_id.as_deref() == Some(r.as_str()));
            }
            if let Some(ms) = args.merge_set {
                prs.retain(|p| p.merge_set.as_deref() == Some(ms.as_str()));
            }
            if let Some(st) = args.state {
                let up = st.to_ascii_uppercase();
                prs.retain(|p| {
                    serde_json::to_value(p.state)
                        .ok()
                        .and_then(|v| v.as_str().map(|s| s == up))
                        .unwrap_or(false)
                });
            }
            prs.sort_by_key(|p| (p.merge_order.unwrap_or(u32::MAX), p.pr_number));
            Ok(ok_json(
                json!({ "prs": prs.iter().map(with_id).collect::<Vec<_>>() }),
                redaction,
            ))
        }
        "foundry_pr_read" => {
            let args: IdArgs = parse_args(raw_args)?;
            match repo
                .get::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?
            {
                Some(pr) => Ok(ok_json(json!({ "pr": with_id(&pr) }), redaction)),
                None => Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                )),
            }
        }
        "foundry_pr_diff" => {
            let args: DiffArgs = parse_args(raw_args)?;
            let Some(pr) = repo
                .get::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            let cap = args
                .max_chars
                .unwrap_or(MAX_TOOL_OUTPUT_CHARS)
                .clamp(1, MAX_TOOL_OUTPUT_CHARS);
            let raw = pr.diff_preview.unwrap_or_default();
            let truncated = raw.chars().count() > cap;
            let diff: String = raw.chars().take(cap).collect();
            Ok(ok_json(
                json!({ "id": pr.id, "truncated": truncated, "diff": diff }),
                redaction,
            ))
        }
        "foundry_pr_update" => {
            let args: UpdateArgs = parse_args(raw_args)?;
            let Some(mut pr) = repo
                .get::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if let Some(v) = args.title {
                pr.title = Some(v);
            }
            if let Some(v) = args.merge_set {
                pr.merge_set = if v.is_empty() { None } else { Some(v) };
            }
            if let Some(v) = args.merge_order {
                pr.merge_order = Some(v);
            }
            if let Some(v) = args.room_id {
                let up = v.to_ascii_uppercase();
                if !valid_room(&up) {
                    return Err((ERR_INVALID_PARAMS, format!("invalid room_id {v:?}")));
                }
                pr.room_id = Some(up);
            }
            if let Some(v) = args.ci_status {
                pr.ci_status = v.to_ascii_uppercase();
            }
            if let Some(v) = args.review_status {
                pr.review_status = v.to_ascii_uppercase();
            }
            if let Some(v) = args.diff_preview {
                pr.diff_preview = Some(v);
            }
            repo.put(pr.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.pr.update",
                    &pr.id,
                    json!({ "merge_set": pr.merge_set }),
                )
                .await;
            Ok(ok_json(json!({ "pr": with_id(&pr) }), redaction))
        }
        "foundry_pr_approve" => {
            let args: IdArgs = parse_args(raw_args)?;
            let Some(mut pr) = repo
                .get::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if pr.state != PrState::Open {
                return Ok(err_json(
                    json!({ "error": "not_open", "id": args.id }),
                    redaction,
                ));
            }
            pr.review_status = "APPROVED".to_string();
            repo.put(pr.clone()).await.map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.pr.approve", &pr.id, json!({}))
                .await;
            Ok(ok_json(json!({ "pr": with_id(&pr) }), redaction))
        }
        "foundry_pr_merge" => {
            let args: MergeArgs = parse_args(raw_args)?;
            let Some(mut pr) = repo
                .get::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?
            else {
                return Ok(err_json(
                    json!({ "error": "not_found", "id": args.id }),
                    redaction,
                ));
            };
            if pr.state != PrState::Open {
                return Ok(err_json(
                    json!({ "error": "not_open", "id": args.id }),
                    redaction,
                ));
            }
            if pr.head_sha != args.expected_head_sha {
                return Ok(err_json(
                    json!({ "error": "stale_head_sha", "expected": args.expected_head_sha, "current": pr.head_sha }),
                    redaction,
                ));
            }
            let ready = is_ci_pass(&pr.ci_status) && is_approved(&pr.review_status);
            if !ready
                && (!args.force || args.ack.as_deref().map(str::trim).unwrap_or("").is_empty())
            {
                return Ok(err_json(
                    json!({
                        "error": "not_ready",
                        "ci_status": pr.ci_status,
                        "review_status": pr.review_status,
                        "hint": "All checks must be CI:PASS and APPROVED, or pass force:true with a non-empty ack reason."
                    }),
                    redaction,
                ));
            }
            mark_merged(
                repo,
                &mut pr,
                actor,
                if ready {
                    "foundry.pr.merge"
                } else {
                    "foundry.pr.force_merge"
                },
                json!({ "head_sha": args.expected_head_sha, "force": args.force, "ack": args.ack }),
            )
            .await?;
            Ok(ok_json(json!({ "pr": with_id(&pr) }), redaction))
        }
        "foundry_pr_merge_set" => {
            let args: MergeSetArgs = parse_args(raw_args)?;
            let mut set: Vec<PullRequestRecord> = repo
                .list::<PullRequestRecord>()
                .await
                .map_err(internal)?
                .into_iter()
                .filter(|p| {
                    p.merge_set.as_deref() == Some(args.merge_set.as_str())
                        && p.state == PrState::Open
                })
                .collect();
            if set.is_empty() {
                return Ok(err_json(
                    json!({ "error": "empty_set", "merge_set": args.merge_set }),
                    redaction,
                ));
            }
            set.sort_by_key(|p| (p.merge_order.unwrap_or(u32::MAX), p.pr_number));
            let blockers: Vec<Value> = set
                .iter()
                .filter(|p| !is_ci_pass(&p.ci_status) || !is_approved(&p.review_status))
                .map(|p| json!({ "id": p.id, "ci_status": p.ci_status, "review_status": p.review_status }))
                .collect();
            if !blockers.is_empty() {
                return Ok(err_json(
                    json!({ "error": "set_not_ready", "merge_set": args.merge_set, "blockers": blockers }),
                    redaction,
                ));
            }
            let mut merged_ids = Vec::new();
            for mut pr in set {
                let order = pr.merge_order;
                mark_merged(
                    repo,
                    &mut pr,
                    actor.clone(),
                    "foundry.pr.merge_set",
                    json!({ "merge_set": args.merge_set, "order": order }),
                )
                .await?;
                merged_ids.push(pr.id);
            }
            Ok(ok_json(
                json!({ "merge_set": args.merge_set, "merged": merged_ids }),
                redaction,
            ))
        }
        "foundry_pr_delete" => {
            let args: IdArgs = parse_args(raw_args)?;
            repo.delete::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?;
            let _ = repo
                .audit(actor, "foundry.pr.delete", &args.id, json!({}))
                .await;
            Ok(ok_json(json!({ "deleted": args.id }), redaction))
        }
        other => Err((ERR_INVALID_PARAMS, format!("unknown pr tool: {other}"))),
    }
}
