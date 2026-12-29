//! What happens to agents without work: they are idle from the first sweep that
//! sees them so, and despawned once they have idled for more than ten minutes.

use std::collections::HashMap;

use serde_json::json;

use super::staffing::{GUILDMASTER_SLOT, change_roster, is_idle};
use super::state_machine::OrchestratorError;
use super::storage;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;

pub const DESPAWN_AFTER_SECS: f64 = 600.0;
/// How long an agent called in without a task stays before it counts as idle.
pub const VISIT_SECS: f64 = 60.0;
/// The planner's own runs name their work like this instead of a task id.
pub const PLANNING_PREFIX: &str = "planning: ";

/// What the sweep makes of one agent; `None` leaves it as it is.
fn settle(
    slot: &AgentSlot,
    tasks: &HashMap<String, TaskStatus>,
    paused: bool,
    now: f64,
) -> Option<AgentSlot> {
    if slot.slot_index == GUILDMASTER_SLOT {
        return None;
    }
    let mut next = slot.clone();
    if paused {
        next.idle_since = None;
    } else if is_idle(slot) {
        match slot.idle_since {
            Some(since) if now - since > DESPAWN_AFTER_SECS => {
                next.status = SlotStatus::TerminatedQuarters;
                next.despawned_at = Some(now);
                next.idle_since = None;
                next.pid = None;
                next.bubble = None;
                next.activity = "Despawned after 10 idle minutes".to_string();
            }
            Some(since) if since <= now => {}
            _ => next.idle_since = Some(now),
        }
    } else {
        next.idle_since = None;
        if matches!(slot.status, SlotStatus::Working | SlotStatus::WakingUp) {
            let patience = match slot.current_task.as_deref() {
                None => Some(VISIT_SECS),
                Some(task) if task.starts_with(PLANNING_PREFIX) => None,
                Some(task) => match tasks.get(task) {
                    None => Some(DESPAWN_AFTER_SECS),
                    // The supervisor only starts queued tasks.
                    Some(status)
                        if slot.status == SlotStatus::WakingUp && *status != TaskStatus::Queued =>
                    {
                        Some(VISIT_SECS)
                    }
                    Some(_) => None,
                },
            };
            match (patience, slot.heartbeat_at) {
                (Some(_), None) => next.heartbeat_at = Some(now),
                (Some(patience), Some(seen)) if now - seen > patience => {
                    next.status = SlotStatus::IdlePub;
                    next.last_task = next.current_task.take().or(next.last_task);
                    next.bubble = None;
                    next.idle_since = Some(now);
                }
                _ => {}
            }
        }
    }
    (next != *slot).then_some(next)
}

/// Stamps, settles and despawns agents. Returns the ids of those it despawned.
pub async fn sweep<D: FoundryDb>(repo: &Repo<D>) -> Result<Vec<String>, OrchestratorError> {
    let tasks: HashMap<String, TaskStatus> = repo
        .list::<TaskRecord>()
        .await
        .map_err(storage)?
        .into_iter()
        .map(|task| (task.id, task.status))
        .collect();
    let despawned = change_roster(repo, |roster| {
        let mut changed: Vec<AgentSlot> = roster
            .slots
            .iter()
            .filter_map(|slot| settle(slot, &tasks, roster.state.paused, roster.now))
            .collect();
        if !roster.is_full() {
            changed.extend(roster.waiting_note(false));
        }
        let gone = changed
            .iter()
            .filter(|slot| slot.despawned_at == Some(roster.now))
            .map(|slot| (slot.id.clone(), slot.dwarf_name.clone()))
            .collect::<Vec<_>>();
        (gone, changed)
    })
    .await
    .map_err(storage)?;
    for (id, name) in &despawned {
        repo.audit(
            Actor {
                kind: ActorKind::System,
                id: "supervisor".to_string(),
            },
            "foundry.agent.despawn",
            id,
            json!({ "reason": "idle for more than 10 minutes", "dwarf_name": name }),
        )
        .await
        .map_err(storage)?;
    }
    Ok(despawned.into_iter().map(|(id, _)| id).collect())
}

/// Starts every agent's idle time over, so time the Foundry was closed does not count.
pub async fn restart_idle_clock<D: FoundryDb>(repo: &Repo<D>) -> Result<(), OrchestratorError> {
    change_roster(repo, |roster| {
        let changed = roster
            .slots
            .iter()
            .filter(|slot| slot.idle_since.is_some())
            .cloned()
            .map(|mut slot| {
                slot.idle_since = None;
                slot
            })
            .collect();
        ((), changed)
    })
    .await
    .map_err(storage)
}
