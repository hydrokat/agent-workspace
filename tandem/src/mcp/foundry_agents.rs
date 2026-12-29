//! Foundry MCP tools for agent lifecycle: list, spawn, despawn, dispatch, and redacted logs.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};

use super::protocol::{ERR_INTERNAL, ERR_INVALID_PARAMS};
use super::tools::{err_json, ok_json, parse_args};
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{Actor, AgentSlot, FOUNDRY_ROOMS, SlotRole, SlotStatus};
use crate::foundry::store::repo::Repo;
use crate::sanitize::clean;

pub const MAX_DWARF_NAME_CHARS: usize = 32;

/// Shared across platforms because `foundry::tui` is unix-only.
pub const DWARF_NAMES: [&str; 24] = [
    "Balin Copperbrow",
    "Urist Ironbeard",
    "Doren Runecarver",
    "Kili Stonewright",
    "Gimli Hearthstone",
    "Nori Oakenshield",
    "Thrain Gatekeeper",
    "Bram Deepdelver",
    "Ori Flintbeard",
    "Dwalin Anvilhand",
    "Bofur Coalbeard",
    "Bombur Stoutbarrel",
    "Fili Brasshelm",
    "Gloin Emberforge",
    "Oin Silvervein",
    "Bifur Hammerfist",
    "Dori Goldbraid",
    "Fundin Delverstone",
    "Groin Ironfoot",
    "Nain Quartzvein",
    "Telchar Starforge",
    "Mim Shadowdelver",
    "Thror Crownstone",
    "Borin Vaultwarden",
];

pub fn sanitize_dwarf_name(raw: &str) -> Option<String> {
    let collapsed = clean(raw).split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = collapsed.chars().take(MAX_DWARF_NAME_CHARS).collect();
    let trimmed = trimmed.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub fn allocate_unique_dwarf_name(existing: &HashSet<String>, slot_index: u32) -> String {
    let taken: HashSet<String> = existing.iter().map(|n| n.to_ascii_lowercase()).collect();
    let start = (slot_index as usize) % DWARF_NAMES.len();
    for offset in 0..DWARF_NAMES.len() {
        let candidate = DWARF_NAMES[(start + offset) % DWARF_NAMES.len()];
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate.to_string();
        }
    }
    let base = DWARF_NAMES[start];
    for suffix in 2u32.. {
        let candidate = format!("{base} {suffix}");
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate.chars().take(MAX_DWARF_NAME_CHARS).collect();
        }
    }
    unreachable!()
}

fn clean_and_redact(raw: &str, redaction: &RedactContext, max_chars: usize) -> String {
    redact(&clean(raw), redaction)
        .into_string()
        .chars()
        .take(max_chars)
        .collect()
}

pub const ALLOWED_CLIS: [&str; 4] = ["claude", "gemini", "antigravity-sdk", "agy"];
const MAX_MODEL_LEN: usize = 80;
const MAX_CONVO_LOG: usize = 200;
const MAX_LOG_LINES: usize = 500;

pub fn valid_cli(cli: &str) -> bool {
    ALLOWED_CLIS.contains(&cli)
}

pub fn valid_model_name(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_MODEL_LEN
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
}

pub fn valid_room(room: &str) -> bool {
    FOUNDRY_ROOMS.contains(&room)
}

pub fn default_room_for_role(role: &str) -> &'static str {
    let low = role.to_ascii_lowercase();
    if low.contains("review") || low.contains("sec") || low.contains("hotfix") {
        "BASTION"
    } else if low.contains("design") || low.contains("ux") || low.contains("front") {
        "WORKSHOP"
    } else if low.contains("research") || low.contains("data") || low.contains("doc") {
        "ARCHIVES"
    } else if low.contains("release") || low.contains("demo") || low.contains("integrator") {
        "DEPOT"
    } else if low.contains("scrum") || low.contains("pm") || low.contains("orchestrator") {
        "TAVERN"
    } else {
        "FORGE"
    }
}

pub fn tool_definitions() -> Vec<Value> {
    let ro = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let wr = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false });
    let ds = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false });
    vec![
        json!({
            "name": "foundry_agent_list",
            "description": "List Foundry agent slots with role, CLI, model, tools, repo, room, status, and task.",
            "inputSchema": {
                "type": "object",
                "properties": { "repo_id": { "type": "string" }, "room": { "type": "string" } },
                "additionalProperties": false
            },
            "annotations": ro
        }),
        json!({
            "name": "foundry_agent_spawn",
            "description": "Spawn a Foundry worker agent choosing CLI (claude|gemini|antigravity-sdk|agy), model, role, tools, repo, and room. Enforces max_workers.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "cli": { "type": "string", "enum": ["claude", "gemini", "antigravity-sdk", "agy"] },
                    "model": { "type": "string" },
                    "role": { "type": "string" },
                    "dwarf_name": { "type": "string" },
                    "tools": { "type": "array", "items": { "type": "string" } },
                    "repo_id": { "type": "string" },
                    "room": { "type": "string", "enum": ["FORGE", "WORKSHOP", "ARCHIVES", "TAVERN", "DEPOT", "BASTION"] },
                    "task_id": { "type": "string" },
                    "activity": { "type": "string" }
                },
                "required": ["cli", "role"],
                "additionalProperties": false
            },
            "annotations": wr
        }),
        json!({
            "name": "foundry_agent_despawn",
            "description": "Terminate/despawn a Foundry agent slot and release its current task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["target"],
                "additionalProperties": false
            },
            "annotations": ds
        }),
        json!({
            "name": "foundry_agent_dispatch",
            "description": "Dispatch one Foundry agent (or 'all') to a target room with optional task, bubble, and activity text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "room": { "type": "string", "enum": ["FORGE", "WORKSHOP", "ARCHIVES", "TAVERN", "DEPOT", "BASTION"] },
                    "task_id": { "type": "string" },
                    "bubble": { "type": "string" },
                    "activity": { "type": "string" }
                },
                "required": ["target", "room"],
                "additionalProperties": false
            },
            "annotations": wr
        }),
        json!({
            "name": "foundry_agent_logs",
            "description": "Read bounded, redacted recent log/conversation lines for a Foundry agent slot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "lines": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "required": ["target"],
                "additionalProperties": false
            },
            "annotations": ro
        }),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    room: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    #[serde(default)]
    id: Option<String>,
    cli: String,
    #[serde(default)]
    model: Option<String>,
    role: String,
    #[serde(default)]
    dwarf_name: Option<String>,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    activity: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DespawnArgs {
    target: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchArgs {
    target: String,
    room: String,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    bubble: Option<String>,
    #[serde(default)]
    activity: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogsArgs {
    target: String,
    #[serde(default)]
    lines: Option<usize>,
}

fn with_id<R: crate::foundry::store::models::Record>(rec: &R) -> Value {
    let mut val = serde_json::to_value(rec).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("id".to_string(), json!(rec.id()));
    }
    val
}

fn find_slot<'a>(slots: &'a [AgentSlot], target: &str) -> Option<&'a AgentSlot> {
    let idx = target.parse::<u32>().ok();
    slots.iter().find(|s| {
        s.id == target
            || s.dwarf_name.eq_ignore_ascii_case(target)
            || idx.is_some_and(|i| s.slot_index == i)
    })
}

fn push_convo(slot: &mut AgentSlot, line: String) {
    slot.convo_log.insert(0, line);
    if slot.convo_log.len() > MAX_CONVO_LOG {
        slot.convo_log.truncate(MAX_CONVO_LOG);
    }
}

pub async fn call_tool<D: FoundryDb>(
    name: &str,
    raw_args: Value,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
) -> Result<Value, (i64, String)> {
    match name {
        "foundry_agent_list" => {
            let args: ListArgs = parse_args(raw_args)?;
            let mut slots = repo
                .list::<AgentSlot>()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            if let Some(ref rid) = args.repo_id {
                slots.retain(|s| s.repo_id.as_deref() == Some(rid.as_str()));
            }
            if let Some(ref rm) = args.room {
                slots.retain(|s| s.room.eq_ignore_ascii_case(rm));
            }
            slots.sort_by_key(|s| s.slot_index);
            let list: Vec<Value> = slots.iter().map(with_id).collect();
            Ok(ok_json(json!({ "agents": list }), redaction))
        }
        "foundry_agent_spawn" => {
            let args: SpawnArgs = parse_args(raw_args)?;
            if !valid_cli(&args.cli) {
                let detail = if args.cli == "opencode" {
                    "opencode has no Foundry worker yet; choose claude, gemini, antigravity-sdk, or agy".to_string()
                } else {
                    format!(
                        "invalid cli {:?}: choose claude, gemini, antigravity-sdk, or agy",
                        args.cli
                    )
                };
                return Err((ERR_INVALID_PARAMS, detail));
            }
            if let Some(ref model) = args.model
                && !valid_model_name(model)
            {
                return Err((ERR_INVALID_PARAMS, format!("invalid model name {model:?}")));
            }
            let role_clean: String = clean(&args.role).trim().chars().take(40).collect();
            if role_clean.is_empty() || role_clean.eq_ignore_ascii_case("orchestrator") {
                return Err((
                    ERR_INVALID_PARAMS,
                    "cannot spawn worker with empty or reserved orchestrator role".to_string(),
                ));
            }
            let room = args
                .room
                .as_deref()
                .map(|r| r.to_ascii_uppercase())
                .unwrap_or_else(|| default_room_for_role(&role_clean).to_string());
            if !valid_room(&room) {
                return Err((ERR_INVALID_PARAMS, format!("invalid room {room:?}")));
            }
            let state = repo
                .factory_state()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let slots = repo
                .list::<AgentSlot>()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let active = slots
                .iter()
                .filter(|s| s.status != SlotStatus::TerminatedQuarters)
                .count() as u32;
            if active >= state.max_workers {
                let _ = repo
                    .audit(
                        actor,
                        "foundry.agent.spawn_denied",
                        "max_workers",
                        json!({ "active": active, "max_workers": state.max_workers }),
                    )
                    .await;
                return Ok(err_json(
                    json!({
                        "error": "max_workers_reached",
                        "active": active,
                        "max_workers": state.max_workers
                    }),
                    redaction,
                ));
            }
            let slot_index = slots
                .iter()
                .map(|s| s.slot_index)
                .max()
                .map_or(1, |m| m.saturating_add(1).max(1));
            let id = args
                .id
                .map(|s| clean(&s).trim().chars().take(64).collect::<String>())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("slot-{slot_index}"));
            if id.eq_ignore_ascii_case("orchestrator")
                || id.eq_ignore_ascii_case("slot-0")
                || id == "0"
            {
                return Err((
                    ERR_INVALID_PARAMS,
                    "cannot spawn onto reserved orchestrator slot 0".to_string(),
                ));
            }
            if slots.iter().any(|s| s.id == id) {
                let _ = repo
                    .audit(
                        actor,
                        "foundry.agent.spawn_denied",
                        &id,
                        json!({ "reason": "already_exists" }),
                    )
                    .await;
                return Ok(err_json(
                    json!({ "error": "already_exists", "id": id }),
                    redaction,
                ));
            }
            let task_id = args
                .task_id
                .map(|t| clean(&t).trim().chars().take(64).collect::<String>())
                .filter(|t| !t.is_empty());
            if let Some(ref tid) = task_id
                && slots.iter().any(|s| {
                    s.status != SlotStatus::TerminatedQuarters
                        && s.current_task.as_deref() == Some(tid.as_str())
                })
            {
                let _ = repo
                    .audit(
                        actor,
                        "foundry.agent.spawn_denied",
                        tid,
                        json!({ "reason": "already_assigned" }),
                    )
                    .await;
                return Ok(err_json(
                    json!({ "error": "already_assigned", "task_id": tid }),
                    redaction,
                ));
            }
            let mut existing_names: HashSet<String> = slots
                .iter()
                .filter(|s| s.status != SlotStatus::TerminatedQuarters)
                .map(|s| s.dwarf_name.to_ascii_lowercase())
                .collect();
            existing_names.insert("balin copperbrow".to_string());
            let dwarf_name = match args.dwarf_name.as_deref().and_then(sanitize_dwarf_name) {
                Some(explicit) if existing_names.contains(&explicit.to_ascii_lowercase()) => {
                    return Err((
                        ERR_INVALID_PARAMS,
                        format!("dwarf_name {explicit:?} is already in use or reserved"),
                    ));
                }
                Some(explicit) => explicit,
                None => allocate_unique_dwarf_name(&existing_names, slot_index),
            };
            let raw_activity = args.activity.unwrap_or_else(|| format!("Active in {room}"));
            let activity = clean_and_redact(&raw_activity, redaction, 120);
            let repo_id = args.repo_id.map(|r| clean_and_redact(&r, redaction, 64));
            let tools: Vec<String> = args
                .tools
                .into_iter()
                .take(32)
                .map(|t| clean_and_redact(&t, redaction, 64))
                .filter(|t| !t.is_empty())
                .collect();
            let slot = AgentSlot {
                id: id.clone(),
                slot_index,
                dwarf_name,
                dwarf_role: role_clean.clone(),
                tech_role: role_clean.clone(),
                role: SlotRole::for_tech_role(&role_clean),
                status: SlotStatus::WakingUp,
                current_task: task_id,
                pid: None,
                heartbeat_at: Some(repo.now()),
                room: room.clone(),
                pos_x: 0,
                pos_y: 0,
                activity,
                mood: "focused".to_string(),
                last_task: None,
                prs_merged: 0,
                repo_id,
                cli: Some(args.cli),
                model: args.model,
                tools,
                bubble: Some("ready!".to_string()),
                convo_log: vec![format!("Spawned in {room}")],
            };
            repo.put(slot.clone())
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.agent.spawn",
                    &id,
                    json!({
                        "cli": slot.cli,
                        "model": slot.model,
                        "room": room,
                        "role": slot.tech_role,
                        "dwarf_name": slot.dwarf_name,
                        "task_id": slot.current_task,
                        "repo_id": slot.repo_id,
                    }),
                )
                .await;
            Ok(ok_json(json!({ "agent": with_id(&slot) }), redaction))
        }
        "foundry_agent_despawn" => {
            let args: DespawnArgs = parse_args(raw_args)?;
            let slots = repo
                .list::<AgentSlot>()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let Some(mut slot) = find_slot(&slots, &args.target).cloned() else {
                return Ok(err_json(
                    json!({ "error": "not_found", "target": args.target }),
                    redaction,
                ));
            };
            if slot.slot_index == 0 || slot.id == "slot-0" {
                return Err((
                    ERR_INVALID_PARAMS,
                    "cannot despawn reserved orchestrator slot 0".to_string(),
                ));
            }
            let safe_reason = args
                .reason
                .as_deref()
                .map(|r| clean_and_redact(r, redaction, 120))
                .unwrap_or_else(|| "requested".to_string());
            slot.last_task = slot.current_task.take().or(slot.last_task);
            slot.status = SlotStatus::TerminatedQuarters;
            slot.pid = None;
            slot.activity = "In Quarters (despawned)".to_string();
            slot.bubble = Some("dismissed".to_string());
            push_convo(&mut slot, format!("Despawned: {safe_reason}"));
            repo.put(slot.clone())
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.agent.despawn",
                    &slot.id,
                    json!({ "reason": safe_reason }),
                )
                .await;
            Ok(ok_json(json!({ "agent": with_id(&slot) }), redaction))
        }
        "foundry_agent_dispatch" => {
            let args: DispatchArgs = parse_args(raw_args)?;
            let room = args.room.to_ascii_uppercase();
            if !valid_room(&room) {
                return Err((ERR_INVALID_PARAMS, format!("invalid room {room:?}")));
            }
            let slots = repo
                .list::<AgentSlot>()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let targets: Vec<AgentSlot> = if args.target.eq_ignore_ascii_case("all") {
                slots
                    .into_iter()
                    .filter(|s| s.status != SlotStatus::TerminatedQuarters && s.slot_index != 0)
                    .collect()
            } else {
                match find_slot(&slots, &args.target).cloned() {
                    Some(s) if s.slot_index == 0 || s.id == "slot-0" => {
                        return Err((
                            ERR_INVALID_PARAMS,
                            "cannot dispatch reserved orchestrator slot 0".to_string(),
                        ));
                    }
                    Some(s) => vec![s],
                    None => {
                        return Ok(err_json(
                            json!({ "error": "not_found", "target": args.target }),
                            redaction,
                        ));
                    }
                }
            };
            let mut updated = Vec::new();
            let safe_task = args
                .task_id
                .as_deref()
                .map(|t| clean_and_redact(t, redaction, 64))
                .filter(|t| !t.is_empty());
            let safe_bubble = args
                .bubble
                .as_deref()
                .map(|b| clean_and_redact(b, redaction, 80))
                .unwrap_or_else(|| format!("-> {room}"));
            let safe_act = args
                .activity
                .as_deref()
                .map(|a| clean_and_redact(a, redaction, 120))
                .unwrap_or_else(|| format!("Dispatched to {room}"));
            for mut slot in targets {
                slot.room = room.clone();
                if let Some(ref tid) = safe_task {
                    slot.current_task = Some(tid.clone());
                }
                if slot.status == SlotStatus::IdlePub || slot.status == SlotStatus::WakingUp {
                    slot.status = SlotStatus::Working;
                }
                let bubble = safe_bubble.clone();
                let act = safe_act.clone();
                slot.bubble = Some(bubble);
                slot.activity = act.clone();
                slot.heartbeat_at = Some(repo.now());
                push_convo(&mut slot, act);
                repo.put(slot.clone())
                    .await
                    .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
                updated.push(with_id(&slot));
            }
            let _ = repo
                .audit(
                    actor,
                    "foundry.agent.dispatch",
                    &args.target,
                    json!({ "room": room, "count": updated.len() }),
                )
                .await;
            Ok(ok_json(json!({ "dispatched": updated }), redaction))
        }
        "foundry_agent_logs" => {
            let args: LogsArgs = parse_args(raw_args)?;
            let slots = repo
                .list::<AgentSlot>()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let Some(slot) = find_slot(&slots, &args.target) else {
                return Ok(err_json(
                    json!({ "error": "not_found", "target": args.target }),
                    redaction,
                ));
            };
            let limit = args.lines.unwrap_or(50).clamp(1, MAX_LOG_LINES);
            let lines: Vec<&String> = slot.convo_log.iter().take(limit).collect();
            Ok(ok_json(
                json!({
                    "id": slot.id,
                    "room": slot.room,
                    "status": slot.status,
                    "lines": lines
                }),
                redaction,
            ))
        }
        other => Err((ERR_INVALID_PARAMS, format!("unknown agent tool: {other}"))),
    }
}

#[cfg(test)]
mod spawn_guard_tests {
    use super::*;
    use crate::foundry::store::FakeFoundryDb;

    #[tokio::test]
    async fn spawn_reserves_slot_zero_assigns_unique_dwarf_names_and_dedupes_task() {
        let db = std::sync::Arc::new(FakeFoundryDb::new());
        let repo = Repo::new(db);
        let redaction = RedactContext::default();
        let actor = Actor {
            kind: crate::foundry::store::models::ActorKind::Agent,
            id: "orchestrator".into(),
        };

        let rejected = call_tool(
            "foundry_agent_spawn",
            json!({ "id": "orchestrator", "cli": "claude", "role": "planner" }),
            &repo,
            actor.clone(),
            &redaction,
        )
        .await;
        assert!(rejected.is_err());

        let first = call_tool(
            "foundry_agent_spawn",
            json!({ "cli": "claude", "role": "planner", "task_id": "idea-1" }),
            &repo,
            actor.clone(),
            &redaction,
        )
        .await
        .unwrap();
        let text = first["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["agent"]["slot_index"], 1);
        let name1 = parsed["agent"]["dwarf_name"].as_str().unwrap().to_string();
        assert!(name1.contains(' '), "expected dwarven name, got {name1}");

        let dup = call_tool(
            "foundry_agent_spawn",
            json!({ "cli": "claude", "role": "planner", "task_id": "idea-1" }),
            &repo,
            actor.clone(),
            &redaction,
        )
        .await
        .unwrap();
        assert_eq!(dup["isError"], true);

        let second = call_tool(
            "foundry_agent_spawn",
            json!({
                "cli": "claude",
                "role": "backend",
                "dwarf_name": "\x1b[31m   \x1b[0m",
                "activity": "key=sk-1234\x1b[0m567890abcdefghijklmnop"
            }),
            &repo,
            actor.clone(),
            &redaction,
        )
        .await
        .unwrap();
        let text2 = second["content"][0]["text"].as_str().unwrap();
        let parsed2: Value = serde_json::from_str(text2).unwrap();
        let name2 = parsed2["agent"]["dwarf_name"].as_str().unwrap();
        assert_ne!(name1, name2);
        let act2 = parsed2["agent"]["activity"].as_str().unwrap();
        assert!(!act2.contains("sk-1234567890"));

        assert!(
            call_tool(
                "foundry_agent_spawn",
                json!({ "id": " slot-0 ", "cli": "claude", "role": "backend" }),
                &repo,
                actor.clone(),
                &redaction,
            )
            .await
            .is_err()
        );
        assert!(
            call_tool(
                "foundry_agent_spawn",
                json!({ "cli": "claude", "role": "orchestrator" }),
                &repo,
                actor.clone(),
                &redaction,
            )
            .await
            .is_err()
        );
        assert!(
            call_tool(
                "foundry_agent_spawn",
                json!({ "cli": "claude", "role": "backend", "dwarf_name": "Balin Copperbrow" }),
                &repo,
                actor,
                &redaction,
            )
            .await
            .is_err()
        );
    }
}
