//! Foundry MCP tools for agent lifecycle: list, spawn, despawn, dispatch, and redacted logs.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Value, json};

use super::protocol::{ERR_INTERNAL, ERR_INVALID_PARAMS};
use super::tools::{err_json, ok_json, parse_args};
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::orchestrator::staffing::{
    Roster, assign, can_be_called_back, change_roster, is_idle,
};
use crate::foundry::orchestrator::supervisor::slot_role;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{
    Actor, AgentSlot, FOUNDRY_ROOMS, SlotRole, SlotStatus, TaskRecord, TaskStatus,
};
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

/// The dwarven title of a technical role.
pub fn dwarf_title(tech_role: &str) -> &'static str {
    match tech_role {
        "orchestrator" => "Guildmaster",
        "planner" => "Guild Chronicler",
        "backend developer" => "Forge Master",
        "frontend developer" => "Stonewright",
        "api engineer" => "Runesmith",
        "qa engineer" => "Tunnel Scout",
        "integrator / qa" => "Gate Warden",
        _ => "Journeyman",
    }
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
                    "reason": { "type": "string" },
                    "force": { "type": "boolean" }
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
    #[serde(default)]
    force: bool,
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

/// Why the roster was left as it is.
enum Denied {
    Invalid(String),
    Refused { subject: String, reply: Value },
}

impl Denied {
    fn refused(subject: &str, reply: Value) -> Self {
        Self::Refused {
            subject: subject.to_string(),
            reply,
        }
    }

    fn full(roster: &Roster) -> Self {
        Self::refused(
            "max_workers",
            json!({
                "error": "max_workers_reached",
                "active": roster.busy(),
                "max_workers": roster.state.max_workers,
                "hint": "wait for an agent to finish; do not stop one to make room"
            }),
        )
    }
}

/// A checked and cleaned `foundry_agent_spawn` call.
struct SpawnRequest {
    id: Option<String>,
    dwarf_name: Option<String>,
    role: String,
    room: String,
    task_id: Option<String>,
    activity: String,
    repo_id: Option<String>,
    tools: Vec<String>,
    cli: String,
    model: Option<String>,
}

impl SpawnRequest {
    /// Whether `slot` could do the work a new agent is asked for.
    fn suits(&self, slot: &AgentSlot) -> bool {
        slot_role(slot) == SlotRole::for_tech_role(&self.role)
            && slot.cli.as_ref().is_none_or(|cli| *cli == self.cli)
            && (self.model.is_none() || slot.model.is_none() || slot.model == self.model)
    }
}

fn spawn(roster: &Roster, request: &SpawnRequest) -> Result<AgentSlot, Denied> {
    if roster.is_full() {
        return Err(Denied::full(roster));
    }
    let slot_index = roster.next_index();
    let id = request
        .id
        .clone()
        .unwrap_or_else(|| format!("slot-{slot_index}"));
    if roster.slots.iter().any(|slot| slot.id == id) {
        return Err(Denied::refused(
            &id,
            json!({ "error": "already_exists", "id": id }),
        ));
    }
    if let Some(task) = &request.task_id {
        let assigned = roster.slots.iter().any(|slot| {
            slot.status != SlotStatus::TerminatedQuarters
                && slot.current_task.as_ref() == Some(task)
        });
        if assigned {
            return Err(Denied::refused(
                task,
                json!({ "error": "already_assigned", "task_id": task }),
            ));
        }
    }
    let mut free = roster.slots.iter().filter(|slot| request.suits(slot));
    let reusable = free
        .clone()
        .find(|slot| is_idle(slot))
        .or_else(|| free.find(|slot| can_be_called_back(slot)));
    if let Some(slot) = reusable {
        return Err(Denied::refused(
            &id,
            json!({
                "error": "agent_available",
                "agent": slot.id,
                "dwarf_name": slot.dwarf_name,
                "hint": "dispatch this agent instead of spawning one"
            }),
        ));
    }
    let names = roster.names();
    let dwarf_name = match &request.dwarf_name {
        Some(name) if names.contains(&name.to_ascii_lowercase()) => {
            return Err(Denied::Invalid(format!(
                "dwarf_name {name:?} is already in use or reserved"
            )));
        }
        Some(name) => name.clone(),
        None => allocate_unique_dwarf_name(&names, slot_index),
    };
    Ok(AgentSlot {
        id,
        slot_index,
        dwarf_name,
        dwarf_role: request.role.clone(),
        tech_role: request.role.clone(),
        role: SlotRole::for_tech_role(&request.role),
        status: SlotStatus::WakingUp,
        current_task: request.task_id.clone(),
        pid: None,
        heartbeat_at: Some(roster.now),
        room: request.room.clone(),
        pos_x: 0,
        pos_y: 0,
        activity: request.activity.clone(),
        mood: "focused".to_string(),
        last_task: None,
        prs_merged: 0,
        repo_id: request.repo_id.clone(),
        cli: Some(request.cli.clone()),
        model: request.model.clone(),
        tools: request.tools.clone(),
        bubble: Some("ready!".to_string()),
        convo_log: vec![format!("Spawned in {}", request.room)],
        idle_since: None,
        despawned_at: None,
    })
}

/// A checked and cleaned `foundry_agent_dispatch` call.
struct DispatchOrder {
    room: String,
    task: Option<String>,
    bubble: String,
    activity: String,
}

/// The targets as the order leaves them. The supervisor starts an agent that is
/// waking up for a queued task; nothing else runs the task of any other agent.
fn dispatch(
    roster: &Roster,
    target: &str,
    order: &DispatchOrder,
    tasks: &HashMap<String, TaskStatus>,
) -> Result<Vec<AgentSlot>, Denied> {
    let targets: Vec<AgentSlot> = if target.eq_ignore_ascii_case("all") {
        roster
            .slots
            .iter()
            .filter(|s| s.status != SlotStatus::TerminatedQuarters && s.slot_index != 0)
            .cloned()
            .collect()
    } else {
        match find_slot(&roster.slots, target) {
            Some(slot) if slot.slot_index == 0 => {
                return Err(Denied::Invalid(
                    "cannot dispatch reserved orchestrator slot 0".to_string(),
                ));
            }
            Some(slot) => vec![slot.clone()],
            None => {
                return Err(Denied::refused(
                    target,
                    json!({ "error": "not_found", "target": target }),
                ));
            }
        }
    };
    let mut places = roster.state.max_workers.saturating_sub(roster.busy());
    let mut sent = Vec::with_capacity(targets.len());
    for mut slot in targets {
        let resting = is_idle(&slot) || can_be_called_back(&slot);
        if slot.status == SlotStatus::TerminatedQuarters && !resting {
            return Err(Denied::refused(
                &slot.id,
                json!({ "error": "dismissed", "agent": slot.id }),
            ));
        }
        if let Some(task) = &order.task {
            let Some(status) = tasks.get(task) else {
                return Err(Denied::refused(
                    task,
                    json!({
                        "error": "not_a_task",
                        "task_id": task,
                        "hint": "foundry_agent_dispatch only launches queued tasks; use /retry I#n or the Inbox tab for ideas"
                    }),
                ));
            };
            if *status != TaskStatus::Queued {
                return Err(Denied::refused(
                    task,
                    json!({
                        "error": "task_not_queued",
                        "task_id": task,
                        "status": status,
                        "hint": "only queued tasks can be dispatched"
                    }),
                ));
            }
            let current = slot.current_task.as_ref().filter(|now| *now != task);
            let under_way = current
                .and_then(|now| tasks.get(now))
                .is_some_and(|status| status.is_foundry_owned() && *status != TaskStatus::Merged);
            if under_way {
                return Err(Denied::refused(
                    &slot.id,
                    json!({ "error": "busy", "agent": slot.id, "task_id": slot.current_task }),
                ));
            }
            if resting && places == 0 {
                return Err(Denied::full(roster));
            }
            if current.is_some() || slot.current_task.is_none() {
                assign(&mut slot, task, SlotStatus::WakingUp);
            }
            places = places.saturating_sub(u32::from(resting));
        } else if resting && places > 0 {
            slot.status = SlotStatus::WakingUp;
            slot.idle_since = None;
            slot.despawned_at = None;
            places -= 1;
        }
        slot.room = order.room.clone();
        slot.bubble = Some(order.bubble.clone());
        slot.activity = order.activity.clone();
        slot.heartbeat_at = Some(roster.now);
        push_convo(&mut slot, order.activity.clone());
        sent.push(slot);
    }
    Ok(sent)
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
            let id = args
                .id
                .map(|s| clean(&s).trim().chars().take(64).collect::<String>())
                .filter(|s| !s.is_empty());
            if id.as_deref().is_some_and(|id| {
                id.eq_ignore_ascii_case("orchestrator")
                    || id.eq_ignore_ascii_case("slot-0")
                    || id == "0"
            }) {
                return Err((
                    ERR_INVALID_PARAMS,
                    "cannot spawn onto reserved orchestrator slot 0".to_string(),
                ));
            }
            let request = SpawnRequest {
                id,
                dwarf_name: args.dwarf_name.as_deref().and_then(sanitize_dwarf_name),
                role: role_clean,
                task_id: args
                    .task_id
                    .map(|t| clean(&t).trim().chars().take(64).collect::<String>())
                    .filter(|t| !t.is_empty()),
                activity: clean_and_redact(
                    &args.activity.unwrap_or_else(|| format!("Active in {room}")),
                    redaction,
                    120,
                ),
                room,
                repo_id: args.repo_id.map(|r| clean_and_redact(&r, redaction, 64)),
                tools: args
                    .tools
                    .into_iter()
                    .take(32)
                    .map(|t| clean_and_redact(&t, redaction, 64))
                    .filter(|t| !t.is_empty())
                    .collect(),
                cli: args.cli,
                model: args.model,
            };
            let decided = change_roster(repo, |roster| match spawn(roster, &request) {
                Ok(slot) => (Ok(slot.clone()), vec![slot]),
                Err(denied) => (Err(denied), Vec::new()),
            })
            .await
            .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let slot = match decided {
                Ok(slot) => slot,
                Err(Denied::Invalid(why)) => return Err((ERR_INVALID_PARAMS, why)),
                Err(Denied::Refused { subject, reply }) => {
                    let _ = repo
                        .audit(actor, "foundry.agent.spawn_denied", &subject, reply.clone())
                        .await;
                    return Ok(err_json(reply, redaction));
                }
            };
            let _ = repo
                .audit(
                    actor,
                    "foundry.agent.spawn",
                    &slot.id,
                    json!({
                        "cli": slot.cli,
                        "model": slot.model,
                        "room": slot.room,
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
            let safe_target = clean_and_redact(&args.target, redaction, 64);
            let safe_reason = args
                .reason
                .as_deref()
                .map(|r| clean_and_redact(r, redaction, 120))
                .unwrap_or_else(|| "requested".to_string());
            if args.force && actor.kind != crate::foundry::store::models::ActorKind::User {
                let reply = json!({
                    "error": "user_confirmation_required",
                    "target": safe_target,
                    "hint": "only the user may force-despawn a working agent"
                });
                let _ = repo
                    .audit(
                        actor,
                        "foundry.agent.despawn_denied",
                        &safe_target,
                        reply.clone(),
                    )
                    .await;
                return Ok(err_json(reply, redaction));
            }
            let force = args.force;
            let outcome = change_roster(repo, |roster| {
                let Some(mut slot) = find_slot(&roster.slots, &args.target).cloned() else {
                    return (
                        Err(Denied::refused(
                            &safe_target,
                            json!({ "error": "not_found", "target": safe_target }),
                        )),
                        Vec::new(),
                    );
                };
                if slot.slot_index == 0 {
                    return (
                        Err(Denied::Invalid(
                            "cannot despawn reserved orchestrator slot 0".to_string(),
                        )),
                        Vec::new(),
                    );
                }
                if (matches!(slot.status, SlotStatus::Working | SlotStatus::PausedHotfix)
                    || (slot.status == SlotStatus::WakingUp && slot.current_task.is_some()))
                    && !force
                {
                    return (
                        Err(Denied::refused(
                            &slot.id,
                            json!({
                                "error": "busy",
                                "agent": slot.id,
                                "status": slot.status,
                                "task_id": slot.current_task,
                                "hint": "wait until the implementing agent finishes before despawning it"
                            }),
                        )),
                        Vec::new(),
                    );
                }
                slot.last_task = slot.current_task.take().or(slot.last_task);
                slot.status = SlotStatus::TerminatedQuarters;
                slot.idle_since = None;
                slot.despawned_at = None;
                slot.pid = None;
                slot.activity = "In Quarters (despawned)".to_string();
                slot.bubble = Some("dismissed".to_string());
                push_convo(&mut slot, format!("Despawned: {safe_reason}"));
                (Ok(slot.clone()), vec![slot])
            })
            .await
            .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let slot = match outcome {
                Ok(slot) => slot,
                Err(Denied::Invalid(why)) => return Err((ERR_INVALID_PARAMS, why)),
                Err(Denied::Refused { subject, reply }) => {
                    let _ = repo
                        .audit(
                            actor,
                            "foundry.agent.despawn_denied",
                            &subject,
                            reply.clone(),
                        )
                        .await;
                    return Ok(err_json(reply, redaction));
                }
            };
            let _ = repo
                .audit(
                    actor,
                    "foundry.agent.despawn",
                    &slot.id,
                    json!({ "reason": safe_reason, "force": force }),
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
            let target = clean_and_redact(&args.target, redaction, 64);
            let order = DispatchOrder {
                task: args
                    .task_id
                    .as_deref()
                    .map(|t| clean_and_redact(t, redaction, 64))
                    .filter(|t| !t.is_empty()),
                bubble: args
                    .bubble
                    .as_deref()
                    .map(|b| clean_and_redact(b, redaction, 80))
                    .unwrap_or_else(|| format!("-> {room}")),
                activity: args
                    .activity
                    .as_deref()
                    .map(|a| clean_and_redact(a, redaction, 120))
                    .unwrap_or_else(|| format!("Dispatched to {room}")),
                room: room.clone(),
            };
            let tasks: HashMap<String, TaskStatus> = repo
                .list::<TaskRecord>()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?
                .into_iter()
                .map(|task| (task.id, task.status))
                .collect();
            let decided = change_roster(repo, |roster| {
                match dispatch(roster, &target, &order, &tasks) {
                    Ok(slots) => (Ok(slots.clone()), slots),
                    Err(denied) => (Err(denied), Vec::new()),
                }
            })
            .await
            .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let updated: Vec<Value> = match decided {
                Ok(slots) => slots.iter().map(with_id).collect(),
                Err(Denied::Invalid(why)) => return Err((ERR_INVALID_PARAMS, why)),
                Err(Denied::Refused { subject, reply }) => {
                    let _ = repo
                        .audit(
                            actor,
                            "foundry.agent.dispatch_denied",
                            &subject,
                            reply.clone(),
                        )
                        .await;
                    return Ok(err_json(reply, redaction));
                }
            };
            let _ = repo
                .audit(
                    actor,
                    "foundry.agent.dispatch",
                    &target,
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
