//! `tandem mcp`: stdio Model Context Protocol server exposing specs, sprints, and knowledge.

pub mod foundry_agents;
pub mod foundry_prs;
pub mod foundry_tui;
pub mod foundry_work;
pub mod protocol;
pub mod tools;

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use serde_json::{Value, json};

use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{Actor, ActorKind, AgentSlot, SlotRole, SlotStatus};
use crate::foundry::store::repo::Repo;
use crate::sanitize::clean;
use protocol::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, JsonRpcRequest, JsonRpcResponse,
    LineRead, MAX_MCP_LINE_BYTES, initialize_result, parse_request_line, read_bounded_line,
};

#[derive(Args, Debug, PartialEq, Eq)]
pub struct McpArgs {
    #[arg(long, help = "workspace root directory")]
    pub root: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPolicy {
    ReadOnly,
    WorkerAllowed,
    OrchestratorOrUser,
}

pub fn tool_policy(name: &str) -> ToolPolicy {
    if matches!(
        name,
        "workspace_status"
            | "spec_list"
            | "spec_show"
            | "spec_read"
            | "spec_lint"
            | "sprint_list"
            | "sprint_show"
            | "sprint_status"
            | "kb_list"
            | "kb_search"
            | "kb_read"
            | "foundry_agent_list"
            | "foundry_agent_logs"
            | "foundry_idea_list"
            | "foundry_idea_read"
            | "foundry_task_list"
            | "foundry_query_list"
            | "foundry_activity_list"
            | "foundry_repo_list"
            | "foundry_pr_list"
            | "foundry_pr_read"
            | "foundry_pr_diff"
            | "foundry_tui_state_get"
    ) {
        return ToolPolicy::ReadOnly;
    }
    if matches!(
        name,
        "foundry_agent_spawn"
            | "foundry_agent_despawn"
            | "foundry_agent_dispatch"
            | "foundry_idea_delete"
            | "foundry_repo_add"
            | "foundry_repo_update"
            | "foundry_repo_delete"
            | "foundry_pr_approve"
            | "foundry_pr_update"
            | "foundry_pr_merge"
            | "foundry_pr_merge_set"
            | "foundry_pr_delete"
            | "foundry_query_answer"
            | "foundry_query_delete"
            | "foundry_tui_state_update"
            | "foundry_activity_update"
            | "foundry_activity_delete"
            | "foundry_activity_clear"
            | "sprint_delete"
            | "tandem_mode_switch"
            | "kb_sync"
    ) {
        return ToolPolicy::OrchestratorOrUser;
    }
    ToolPolicy::WorkerAllowed
}

pub fn mcp_actor() -> Actor {
    let role = std::env::var("TANDEM_ROLE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "mcp".to_string());
    let session = std::env::var("TANDEM_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let id = match session {
        Some(sid) => format!("{role}:{sid}"),
        None => role,
    };
    Actor {
        kind: ActorKind::Agent,
        id,
    }
}

pub async fn handle_request<D: FoundryDb>(
    req: &JsonRpcRequest,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
    workspace: Option<&Path>,
) -> Option<JsonRpcResponse> {
    let id = req.id.clone()?;
    let params = req.params.clone().unwrap_or_else(|| json!({}));

    let resp = match req.method.as_str() {
        "initialize" => {
            let client_ver = params.get("protocolVersion").and_then(Value::as_str);
            JsonRpcResponse::ok(id, initialize_result(client_ver))
        }
        "ping" => JsonRpcResponse::ok(id, json!({})),
        "tools/list" => JsonRpcResponse::ok(id, json!({ "tools": tools::tool_definitions() })),
        "tools/call" => {
            let name = match params.get("name").and_then(Value::as_str) {
                Some(n) => n,
                None => {
                    return Some(JsonRpcResponse::err(
                        id,
                        ERR_INVALID_PARAMS,
                        "tools/call requires string field 'name'",
                    ));
                }
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return Some(JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    "tools/call 'arguments' must be an object",
                ));
            }
            if is_orchestrator_actor(&actor) && tools::TOOL_NAMES.contains(&name) {
                record_orchestrator_activity(repo, name, redaction).await;
            }
            match tools::call_tool(name, arguments, repo, actor, redaction, workspace).await {
                Ok(result) => JsonRpcResponse::ok(id, result),
                Err((code, msg)) => JsonRpcResponse::err(id, code, msg),
            }
        }
        "resources/list" => {
            let cursor = params.get("cursor").and_then(Value::as_str);
            match tools::list_resources(repo, cursor).await {
                Ok(result) => JsonRpcResponse::ok(id, result),
                Err(msg) => JsonRpcResponse::err(id, ERR_INVALID_REQUEST, msg),
            }
        }
        "resources/read" => {
            let uri = match params.get("uri").and_then(Value::as_str) {
                Some(u) => u,
                None => {
                    return Some(JsonRpcResponse::err(
                        id,
                        ERR_INVALID_PARAMS,
                        "resources/read requires string field 'uri'",
                    ));
                }
            };
            match tools::read_resource(repo, uri, redaction).await {
                Ok(result) => JsonRpcResponse::ok(id, result),
                Err((code, msg)) => JsonRpcResponse::err(id, code, msg),
            }
        }
        other if other.starts_with("notifications/") => return None,
        other => JsonRpcResponse::err(id, ERR_METHOD_NOT_FOUND, format!("unknown method: {other}")),
    };
    Some(resp)
}

pub fn orchestrator_room_for_tool(tool_name: &str) -> &'static str {
    if tool_name.starts_with("spec_")
        || tool_name.starts_with("kb_")
        || tool_name.starts_with("foundry_idea_")
    {
        "ARCHIVES"
    } else if tool_name.starts_with("sprint_") || tool_name.starts_with("foundry_query_") {
        "TAVERN"
    } else if tool_name.starts_with("foundry_pr_") {
        "DEPOT"
    } else if tool_name.starts_with("foundry_task_") || tool_name.starts_with("foundry_agent_") {
        "FORGE"
    } else {
        "TAVERN"
    }
}

fn is_orchestrator_actor(actor: &Actor) -> bool {
    actor.kind == ActorKind::Agent
        && (actor.id == "orchestrator" || actor.id.starts_with("orchestrator:"))
}

pub async fn record_orchestrator_activity<D: FoundryDb>(
    repo: &Repo<D>,
    tool_name: &str,
    redaction: &RedactContext,
) {
    let room = orchestrator_room_for_tool(tool_name);
    let safe_tool: String = redact(&clean(tool_name), redaction)
        .into_string()
        .chars()
        .take(40)
        .collect();
    let activity = format!("Running {safe_tool}");
    let bubble = format!("mcp: {safe_tool}");
    let now = repo.now();
    if let Ok(Some(mut slot)) = repo.get::<AgentSlot>("slot-0").await {
        slot.status = SlotStatus::Working;
        slot.room = room.to_string();
        slot.activity = activity;
        slot.bubble = Some(bubble);
        slot.heartbeat_at = Some(now);
        let _ = repo.put(slot).await;
    } else {
        let slot = AgentSlot {
            id: "slot-0".to_string(),
            slot_index: 0,
            dwarf_name: "Balin Copperbrow".to_string(),
            dwarf_role: "Guildmaster".to_string(),
            tech_role: "orchestrator".to_string(),
            role: SlotRole::for_tech_role("orchestrator"),
            status: SlotStatus::Working,
            current_task: None,
            pid: None,
            heartbeat_at: Some(now),
            room: room.to_string(),
            pos_x: 0,
            pos_y: 0,
            activity,
            mood: "focused".to_string(),
            last_task: None,
            prs_merged: 0,
            repo_id: None,
            cli: None,
            model: None,
            tools: Vec::new(),
            bubble: Some(bubble),
            convo_log: Vec::new(),
            idle_since: None,
            despawned_at: None,
        };
        let _ = repo.put(slot).await;
    }
}

pub async fn serve_stdio<D: FoundryDb, R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
    workspace: Option<&Path>,
) -> std::io::Result<()> {
    loop {
        let line = match read_bounded_line(reader, MAX_MCP_LINE_BYTES)? {
            LineRead::Eof => break,
            LineRead::TooLarge => {
                let err = JsonRpcResponse::err(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    format!("message exceeds {MAX_MCP_LINE_BYTES} bytes"),
                );
                write_json_line(writer, &err)?;
                continue;
            }
            LineRead::Line(s) => s,
        };
        if line.trim().is_empty() {
            continue;
        }
        let req = match parse_request_line(&line) {
            Ok(req) => req,
            Err(err) => {
                write_json_line(writer, &err)?;
                continue;
            }
        };
        if let Some(resp) = handle_request(&req, repo, actor.clone(), redaction, workspace).await {
            write_json_line(writer, &resp)?;
        }
    }
    Ok(())
}

fn write_json_line<W: Write>(writer: &mut W, resp: &JsonRpcResponse) -> std::io::Result<()> {
    let encoded = serde_json::to_string(resp)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    writer.write_all(encoded.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(unix)]
pub fn run_mcp_cmd(args: &McpArgs) -> Result<(), anyhow::Error> {
    use crate::foundry::store::client::RemoteDb;
    use crate::foundry::store::service::ensure_service_running_with;

    let workspace = crate::store_cmd::resolve_root(args.root.as_deref())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let redaction = RedactContext::from_env();
    let actor = mcp_actor();

    runtime.block_on(async move {
        let client = ensure_service_running_with(
            &workspace,
            env!("CARGO_PKG_VERSION"),
            crate::store_cmd::spawn_service,
        )
        .await?;
        let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut reader = stdin.lock();
        let mut writer = stdout.lock();
        serve_stdio(
            &mut reader,
            &mut writer,
            &repo,
            actor,
            &redaction,
            Some(&workspace),
        )
        .await?;
        Ok::<(), anyhow::Error>(())
    })
}

#[cfg(not(unix))]
pub fn run_mcp_cmd(_args: &McpArgs) -> Result<(), anyhow::Error> {
    anyhow::bail!("tandem mcp needs Unix domain sockets; on Windows, run tandem inside WSL")
}

#[cfg(test)]
mod orchestrator_activity_tests {
    use super::*;
    use crate::foundry::store::FakeFoundryDb;

    #[tokio::test]
    async fn mcp_tool_calls_update_orchestrator_slot_zero_room_and_redact() {
        let db = std::sync::Arc::new(FakeFoundryDb::new());
        let repo = Repo::new(db);
        let redaction = RedactContext::default();

        record_orchestrator_activity(&repo, "spec_read", &redaction).await;
        let slot = repo.get::<AgentSlot>("slot-0").await.unwrap().unwrap();
        assert_eq!(slot.status, SlotStatus::Working);
        assert_eq!(slot.room, "ARCHIVES");
        assert!(slot.activity.contains("spec_read"));

        record_orchestrator_activity(&repo, "foundry_pr_list", &redaction).await;
        let slot = repo.get::<AgentSlot>("slot-0").await.unwrap().unwrap();
        assert_eq!(slot.room, "DEPOT");

        record_orchestrator_activity(&repo, "sk-1234567890abcdefghijklmnopqrstuvwxyz", &redaction)
            .await;
        let slot = repo.get::<AgentSlot>("slot-0").await.unwrap().unwrap();
        assert!(!slot.activity.contains("sk-1234567890"));

        record_orchestrator_activity(
            &repo,
            "sk-1234\x1b[0m567890abcdefghijklmnopqrstuvwxyz",
            &redaction,
        )
        .await;
        let slot = repo.get::<AgentSlot>("slot-0").await.unwrap().unwrap();
        assert!(!slot.activity.contains("sk-1234567890"));
        assert!(!is_orchestrator_actor(&Actor {
            kind: ActorKind::Agent,
            id: "worker:s-1".into(),
        }));
        assert!(is_orchestrator_actor(&Actor {
            kind: ActorKind::Agent,
            id: "orchestrator:s-1".into(),
        }));
    }
}
