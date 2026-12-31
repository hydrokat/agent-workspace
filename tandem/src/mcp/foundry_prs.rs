//! Foundry MCP tools for pull requests, coordinated merge sets, and bounded redacted diffs.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::foundry_agents::valid_room;
use super::protocol::{ERR_INTERNAL, ERR_INVALID_PARAMS};
use super::tools::{MAX_TOOL_OUTPUT_CHARS, err_json, ok_json, parse_args};
use crate::factory::redact::RedactContext;
use crate::foundry::forge::{Check, ForgeError, MergeState, ReviewDecision, summarize};
use crate::foundry::orchestrator::merge::{approve, record_merged};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{
    Actor, ActorKind, PrState, PullRequestRecord, ReviewCycleRecord, ReviewVerdict,
};
use crate::foundry::store::repo::Repo;
use crate::prs::CiStatus;

/// Live forge operations used by MCP merge tools so records only change after the forge confirms.
pub trait LiveMergeGate: Send + Sync {
    fn merge_state(&self, pr_number: u64) -> Result<MergeState, ForgeError>;
    fn list_checks(&self, head_sha: &str) -> Result<Vec<Check>, ForgeError>;
    fn merge_pr(&self, pr_number: u64, head_sha: &str, force: bool) -> Result<(), ForgeError>;
}

pub fn tool_definitions() -> Vec<Value> {
    let ro = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let wr = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false });
    let ds = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false });
    vec![
        json!({ "name": "foundry_pr_list", "description": "List Foundry pull requests with optional repo_id, state, or merge_set filter.", "inputSchema": { "type": "object", "properties": { "repo_id": { "type": "string" }, "state": { "type": "string" }, "merge_set": { "type": "string" } }, "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_pr_read", "description": "Read a Foundry pull request record.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_pr_diff", "description": "Return a bounded, secret-redacted unified diff for a Foundry PR.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "max_chars": { "type": "integer", "minimum": 1, "maximum": 65536 } }, "required": ["id"], "additionalProperties": false }, "annotations": ro }),
        json!({ "name": "foundry_pr_update", "description": "Update Foundry PR metadata (title, merge_set, merge_order, room_id, diff_preview). CI and review status come only from the live forge.", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "title": { "type": "string" }, "merge_set": { "type": "string" }, "merge_order": { "type": "integer", "minimum": 1 }, "room_id": { "type": "string" }, "diff_preview": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_pr_approve", "description": "Record user approval for a Foundry PR (user-only).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false }, "annotations": wr }),
        json!({ "name": "foundry_pr_merge", "description": "Merge a Foundry PR through the live forge gate verifying expected head_sha, live CI, and review (user-only; force merge requires explicit user confirmation and non-empty ack).", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" }, "expected_head_sha": { "type": "string" }, "force": { "type": "boolean" }, "ack": { "type": "string" } }, "required": ["id", "expected_head_sha"], "additionalProperties": false }, "annotations": ds }),
        json!({ "name": "foundry_pr_merge_set", "description": "Coordinated merge of an ordered multi-repo PR set through the live forge gate (user-only). Stops at the first failure and reports which PRs merged.", "inputSchema": { "type": "object", "properties": { "merge_set": { "type": "string" } }, "required": ["merge_set"], "additionalProperties": false }, "annotations": ds }),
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

fn require_user_actor(actor: &Actor, redaction: &RedactContext, action: &str) -> Option<Value> {
    let agent_env = crate::factory::approval::AGENT_ENV_VARS
        .iter()
        .any(|var| std::env::var(var).is_ok_and(|v| !v.trim().is_empty()));
    if actor.kind == ActorKind::User && !agent_env {
        return None;
    }
    Some(err_json(
        json!({
            "error": "user_confirmation_required",
            "action": action,
            "hint": "Only a confirmed user action outside an agent session may approve or merge pull requests (including force merge)."
        }),
        redaction,
    ))
}

async fn has_passing_review_cycle<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
    head_sha: &str,
) -> Result<bool, (i64, String)> {
    let mut cycles: Vec<ReviewCycleRecord> = repo
        .list::<ReviewCycleRecord>()
        .await
        .map_err(internal)?
        .into_iter()
        .filter(|c| c.pull_request == pr_id && c.head_sha == head_sha)
        .collect();
    cycles.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.round.cmp(&b.round)));
    Ok(cycles
        .last()
        .is_some_and(|c| c.verdict == ReviewVerdict::Pass))
}

fn ci_label(status: CiStatus) -> &'static str {
    match status {
        CiStatus::Passed => "PASSED",
        CiStatus::Failed => "FAILED",
        CiStatus::Running => "RUNNING",
        CiStatus::Pending => "PENDING",
        CiStatus::Canceled => "CANCELED",
        CiStatus::Manual => "MANUAL",
    }
}

fn review_label(decision: ReviewDecision, passed_cycle: bool) -> &'static str {
    if decision == ReviewDecision::ChangesRequested {
        "CHANGES_REQUESTED"
    } else if decision == ReviewDecision::Approved || passed_cycle {
        "APPROVED"
    } else {
        "PENDING"
    }
}

/// Keeps what the forge showed at the merge, then records the merge.
async fn record_live_merge<D: FoundryDb>(
    repo: &Repo<D>,
    pr: &mut PullRequestRecord,
    live_head_sha: &str,
    ci_status: &str,
    review_status: &str,
) -> Result<(), (i64, String)> {
    pr.state = PrState::Merged;
    pr.head_sha = live_head_sha.to_string();
    pr.ci_status = ci_status.to_string();
    pr.review_status = review_status.to_string();
    repo.put(pr.clone()).await.map_err(internal)?;
    record_merged(repo, &pr.id).await.map_err(internal)
}

pub async fn call_tool<D: FoundryDb>(
    name: &str,
    raw_args: Value,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
) -> Result<Value, (i64, String)> {
    call_tool_with_gate(name, raw_args, repo, actor, redaction, None).await
}

pub async fn call_tool_with_gate<D: FoundryDb>(
    name: &str,
    raw_args: Value,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
    gate: Option<Arc<dyn LiveMergeGate>>,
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
            if let Some(denied) = require_user_actor(&actor, redaction, "foundry_pr_approve") {
                return Ok(denied);
            }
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
            if pr.state != PrState::Open {
                return Ok(err_json(
                    json!({ "error": "not_open", "id": args.id }),
                    redaction,
                ));
            }
            approve(repo, &pr.id, &pr.head_sha, actor)
                .await
                .map_err(internal)?;
            let pr = repo
                .get::<PullRequestRecord>(&args.id)
                .await
                .map_err(internal)?;
            Ok(ok_json(
                json!({ "pr": pr.as_ref().map(with_id) }),
                redaction,
            ))
        }
        "foundry_pr_merge" => {
            let args: MergeArgs = parse_args(raw_args)?;
            if let Some(denied) = require_user_actor(&actor, redaction, "foundry_pr_merge") {
                return Ok(denied);
            }
            if args.force && args.ack.as_deref().map(str::trim).unwrap_or("").is_empty() {
                return Ok(err_json(
                    json!({
                        "error": "ack_required",
                        "hint": "Force merge requires a non-empty ack reason confirming the risk."
                    }),
                    redaction,
                ));
            }
            let Some(gate) = gate else {
                return Ok(err_json(
                    json!({
                        "error": "forge_unavailable",
                        "hint": "No live forge gate is configured; refusing to modify PR state without forge confirmation."
                    }),
                    redaction,
                ));
            };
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

            let state = match gate.merge_state(pr.pr_number) {
                Ok(s) => s,
                Err(err) => {
                    return Ok(err_json(
                        json!({ "error": "forge_error", "detail": err.to_string() }),
                        redaction,
                    ));
                }
            };
            if state.head_sha != args.expected_head_sha {
                return Ok(err_json(
                    json!({ "error": "stale_head_sha", "expected": args.expected_head_sha, "current": state.head_sha }),
                    redaction,
                ));
            }
            let checks = match gate.list_checks(&state.head_sha) {
                Ok(c) => c,
                Err(err) => {
                    return Ok(err_json(
                        json!({ "error": "forge_error", "detail": err.to_string() }),
                        redaction,
                    ));
                }
            };
            let ci = summarize(&checks).status;
            let passed_cycle = has_passing_review_cycle(repo, &pr.id, &state.head_sha).await?;
            let live_ci = ci_label(ci);
            let live_review = review_label(state.review, passed_cycle);
            let verdict = crate::prs::gated_merge::MergeGateEvidence {
                provider: match pr.provider {
                    crate::foundry::store::models::VcsProvider::Github => {
                        crate::prs::VcsProvider::GitHub
                    }
                    crate::foundry::store::models::VcsProvider::Gitlab => {
                        crate::prs::VcsProvider::GitLab
                    }
                },
                pr_number: pr.pr_number,
                head_sha: state.head_sha.clone(),
                review_rounds: u32::from(live_review == "APPROVED"),
                open_review_issues: u32::from(live_review != "APPROVED"),
                ci_status: ci,
                staging_status: crate::prs::gated_merge::StagingGate::NotConfigured,
            };
            let unmet = verdict.unmet_before_staging();
            let ready = state.open && !state.draft && !state.blocked && unmet.is_empty();

            if !state.open || state.draft {
                return Ok(err_json(
                    json!({
                        "error": "not_mergeable",
                        "open": state.open,
                        "draft": state.draft,
                        "hint": "Closed or draft pull requests cannot be merged, even with force."
                    }),
                    redaction,
                ));
            }
            if !ready && !args.force {
                return Ok(err_json(
                    json!({
                        "error": "not_ready",
                        "ci_status": live_ci,
                        "review_status": live_review,
                        "head_sha": state.head_sha,
                        "unmet_gates": format!("{unmet:?}"),
                        "hint": "Live forge checks must be PASS and review APPROVED, or pass force:true with a non-empty ack as a user-confirmed action."
                    }),
                    redaction,
                ));
            }
            let force_ack = if args.force && !ready {
                let ack = crate::prs::gated_merge::ForceMergeAck {
                    pr_number: pr.pr_number,
                    head_sha: state.head_sha.clone(),
                    bypassed_gates: unmet.clone(),
                    acknowledged: args.ack.as_deref().is_some_and(|s| !s.trim().is_empty()),
                };
                if !ack.acknowledged || ack.head_sha != args.expected_head_sha {
                    return Ok(err_json(
                        json!({
                            "error": "ack_required",
                            "hint": "Force merge requires a non-empty ack matching the exact PR and head SHA."
                        }),
                        redaction,
                    ));
                }
                Some(ack)
            } else {
                None
            };
            let action = if force_ack.is_some() {
                "foundry.pr.force_merge"
            } else {
                "foundry.pr.merge"
            };
            repo.audit(
                actor,
                action,
                &pr.id,
                json!({
                    "head_sha": state.head_sha,
                    "ci_status": live_ci,
                    "review_status": live_review,
                    "force": args.force,
                    "bypassed_gates": format!("{unmet:?}"),
                    "ack": args.ack,
                    "phase": "pre_merge"
                }),
            )
            .await
            .map_err(internal)?;

            if let Err(err) = gate.merge_pr(pr.pr_number, &state.head_sha, args.force) {
                return Ok(err_json(
                    json!({ "error": "forge_refused", "detail": err.to_string() }),
                    redaction,
                ));
            }

            record_live_merge(repo, &mut pr, &state.head_sha, live_ci, live_review).await?;
            Ok(ok_json(json!({ "pr": with_id(&pr) }), redaction))
        }
        "foundry_pr_merge_set" => {
            let args: MergeSetArgs = parse_args(raw_args)?;
            if let Some(denied) = require_user_actor(&actor, redaction, "foundry_pr_merge_set") {
                return Ok(denied);
            }
            let Some(gate) = gate else {
                return Ok(err_json(
                    json!({
                        "error": "forge_unavailable",
                        "hint": "No live forge gate is configured; refusing to modify PR state without forge confirmation."
                    }),
                    redaction,
                ));
            };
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

            let mut checked = Vec::with_capacity(set.len());
            let mut blockers = Vec::new();
            for pr in set {
                let state = match gate.merge_state(pr.pr_number) {
                    Ok(s) => s,
                    Err(err) => {
                        blockers.push(json!({ "id": pr.id, "error": err.to_string() }));
                        continue;
                    }
                };
                let checks = match gate.list_checks(&state.head_sha) {
                    Ok(c) => c,
                    Err(err) => {
                        blockers.push(json!({ "id": pr.id, "error": err.to_string() }));
                        continue;
                    }
                };
                let ci = summarize(&checks).status;
                let passed_cycle = has_passing_review_cycle(repo, &pr.id, &state.head_sha).await?;
                let live_ci = ci_label(ci);
                let live_review = review_label(state.review, passed_cycle);
                if !state.open
                    || state.draft
                    || state.blocked
                    || ci != CiStatus::Passed
                    || live_review != "APPROVED"
                {
                    blockers.push(json!({
                        "id": pr.id,
                        "head_sha": state.head_sha,
                        "ci_status": live_ci,
                        "review_status": live_review
                    }));
                    continue;
                }
                checked.push((pr, state.head_sha, live_ci, live_review));
            }
            if !blockers.is_empty() {
                return Ok(err_json(
                    json!({ "error": "set_not_ready", "merge_set": args.merge_set, "blockers": blockers }),
                    redaction,
                ));
            }

            let mut merged_ids = Vec::new();
            for (mut pr, head_sha, live_ci, live_review) in checked {
                let order = pr.merge_order;
                repo.audit(
                    actor.clone(),
                    "foundry.pr.merge_set",
                    &pr.id,
                    json!({ "merge_set": args.merge_set, "order": order, "head_sha": head_sha, "phase": "pre_merge" }),
                )
                .await
                .map_err(internal)?;
                if let Err(err) = gate.merge_pr(pr.pr_number, &head_sha, false) {
                    return Ok(err_json(
                        json!({
                            "error": "merge_failed",
                            "merge_set": args.merge_set,
                            "merged": merged_ids,
                            "failed": pr.id,
                            "detail": err.to_string()
                        }),
                        redaction,
                    ));
                }
                record_live_merge(repo, &mut pr, &head_sha, live_ci, live_review).await?;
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
